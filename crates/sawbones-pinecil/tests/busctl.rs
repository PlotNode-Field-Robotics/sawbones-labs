//! The `Pinecil` reader over `BusctlGatt` with a scripted runner. Every
//! `busctl` output here is synthetic, in the shape systemd 255's
//! `busctl --json=short` printed against a stand-in service. The address is a
//! documentation-range value, not a real device.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sawbones_instrument::{HealthState, Instrument, InstrumentError, ManualClock};
use sawbones_pinecil::{
    list_known_devices, list_known_pinecils, AdapterName, BluetoothAddress, BulkData, BusMethod,
    BusctlConfig, BusctlGatt, Exit, GattSource, Pinecil, RunError, RunOutput, ScriptedRunner,
    CHAR_BUILD, CHAR_BULK_LIVE_DATA, CHAR_DEVICE_ID, CHAR_DEVICE_SERIAL, MAX_LISTED_DEVICES,
    SERVICE_BULK,
};
use sawbones_reading::{Ident, UtcNanos};

const ADDR: &str = "00:00:5E:00:53:01";
const DEV: &str = "/org/bluez/hci0/dev_00_00_5E_00_53_01";
const T: Duration = Duration::from_secs(3);

fn adapter() -> AdapterName {
    AdapterName::new("hci0").unwrap()
}
fn address() -> BluetoothAddress {
    BluetoothAddress::parse(ADDR).unwrap()
}

/// A characteristic object. BlueZ numbers handles in hexadecimal.
fn chr(path: &str, uuid: &str) -> String {
    format!(
        r#""{path}":{{"org.freedesktop.DBus.Introspectable":{{}},"org.bluez.GattCharacteristic1":{{"UUID":{{"type":"s","data":"{uuid}"}},"Service":{{"type":"o","data":"/x"}},"Flags":{{"type":"as","data":["read"]}}}}}}"#
    )
}

struct Dev<'a> {
    path: &'a str,
    address: &'a str,
    name: Option<&'a str>,
    connected: bool,
    resolved: bool,
    uuids: &'a [&'a str],
}

fn device(d: &Dev) -> String {
    let name = d
        .name
        .map(|n| format!(r#""Name":{{"type":"s","data":{}}},"#, serde_json_string(n)))
        .unwrap_or_default();
    let uuids = d
        .uuids
        .iter()
        .map(|u| format!("\"{u}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#""{}":{{"org.bluez.Device1":{{"Address":{{"type":"s","data":"{}"}},{}"Connected":{{"type":"b","data":{}}},"ServicesResolved":{{"type":"b","data":{}}},"UUIDs":{{"type":"as","data":[{}]}}}}}}"#,
        d.path, d.address, name, d.connected, d.resolved, uuids
    )
}

fn serde_json_string(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

fn objects(parts: &[String]) -> Vec<u8> {
    format!(
        r#"{{"type":"a{{oa{{sa{{sv}}}}}}","data":[{{{}}}]}}"#,
        parts.join(",")
    )
    .into_bytes()
}

const BULK_UUID: &str = "9eae1001-9d0d-48c5-aa55-33e27f9bc533";
const BUILD_UUID: &str = "9eae1003-9d0d-48c5-aa55-33e27f9bc533";
const SERIAL_UUID: &str = "9eae1004-9d0d-48c5-aa55-33e27f9bc533";
const ID_UUID: &str = "9eae1005-9d0d-48c5-aa55-33e27f9bc533";
const BULK_PATH: &str = "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char0011";
const BUILD_PATH: &str = "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char0013";
const SERIAL_PATH: &str = "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char0015";
const ID_PATH: &str = "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char0017";

fn tree(connected: bool, resolved: bool, with_chars: bool) -> Vec<u8> {
    let mut parts = vec![
        r#""/org/bluez":{"org.bluez.AgentManager1":{}}"#.to_owned(),
        r#""/org/bluez/hci0":{"org.bluez.Adapter1":{}}"#.to_owned(),
        // Another device on the same adapter, with its own characteristic.
        device(&Dev {
            path: "/org/bluez/hci0/dev_00_00_5E_00_53_02",
            address: "00:00:5E:00:53:02",
            name: Some("Some Other Gadget"),
            connected: true,
            resolved: true,
            uuids: &[],
        }),
        chr(
            "/org/bluez/hci0/dev_00_00_5E_00_53_02/service0001/char0002",
            BULK_UUID,
        ),
        device(&Dev {
            path: DEV,
            address: ADDR,
            name: Some("Pinecil-FAKE001"),
            connected,
            resolved,
            uuids: &[&SERVICE_BULK.to_string()],
        }),
    ];
    if with_chars {
        parts.push(chr(BULK_PATH, BULK_UUID));
        parts.push(chr(BUILD_PATH, BUILD_UUID));
        parts.push(chr(SERIAL_PATH, SERIAL_UUID));
        parts.push(chr(ID_PATH, ID_UUID));
    }
    objects(&parts)
}

fn ay(bytes: &[u8]) -> Vec<u8> {
    let list = bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!(r#"{{"type":"ay","data":[[{list}]]}}"#).into_bytes()
}

fn bulk_bytes() -> Vec<u8> {
    let d = BulkData {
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
    };
    let mut v = Vec::new();
    for w in [
        d.tip_temp_c,
        d.setpoint_c,
        d.input_volt_x10,
        d.handle_temp_x10,
        d.power_level,
        d.power_source_raw,
        d.tip_resistance_x10,
        d.uptime_ds,
        d.last_movement_ds,
        d.max_tip_temp_c,
        d.raw_tip_uv,
        d.hall_sensor,
        d.operating_mode_raw,
        d.est_watts_x10,
    ] {
        v.extend_from_slice(&w.to_le_bytes());
    }
    v
}

fn gatt(runner: ScriptedRunner) -> BusctlGatt<ScriptedRunner> {
    BusctlGatt::new(runner, adapter(), address()).with_pause(|_| {})
}

fn failed(text: &str) -> Result<RunOutput, RunError> {
    Ok(RunOutput::failed(text))
}

fn methods(g: &BusctlGatt<ScriptedRunner>) -> Vec<BusMethod> {
    g.runner().calls().iter().map(|c| c.method()).collect()
}

// ---- happy paths ---------------------------------------------------------

#[test]
fn connected_device_resolves_once_then_reads_with_one_process_each() {
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[1, 2, 3]))))
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[4]))));
    let mut g = gatt(runner);
    assert_eq!(g.read(CHAR_BULK_LIVE_DATA).unwrap(), vec![1, 2, 3]);
    assert_eq!(g.cached_characteristics(), 4);
    assert_eq!(g.read(CHAR_BULK_LIVE_DATA).unwrap(), vec![4]);
    assert!(g.runner().is_finished());
    assert_eq!(
        methods(&g),
        [
            BusMethod::GetManagedObjects,
            BusMethod::ReadValue,
            BusMethod::ReadValue
        ]
    );
    let read = &g.runner().calls()[1];
    assert!(read.args().contains(&BULK_PATH.to_owned()));
    assert!(read
        .args()
        .ends_with(&["ReadValue".to_owned(), "a{sv}".to_owned(), "0".to_owned()]));
    // The other device's identical UUID was not used.
    assert!(!read.args().iter().any(|a| a.contains("53_02")));
}

#[test]
fn a_disconnected_device_is_connected_then_waits_for_services() {
    let waits = Arc::new(Mutex::new(Vec::new()));
    let w = waits.clone();
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(false, false, false))),
        )
        .expect(BusMethod::Connect, Ok(RunOutput::ok("")))
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, false, false))),
        )
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[9]))));
    let mut g = BusctlGatt::new(runner, adapter(), address())
        .with_pause(move |d| w.lock().unwrap().push(d));
    assert_eq!(g.read(CHAR_BULK_LIVE_DATA).unwrap(), vec![9]);
    assert!(g.runner().is_finished());
    assert_eq!(
        waits.lock().unwrap().as_slice(),
        [Duration::from_millis(250)]
    );
    let connect = &g.runner().calls()[1];
    assert!(connect.args().contains(&DEV.to_owned()));
    assert!(connect.args().contains(&"--timeout=20".to_owned()));
}

#[test]
fn connect_is_the_only_state_changing_method_ever_issued() {
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(false, false, false))),
        )
        .expect(BusMethod::Connect, Ok(RunOutput::ok("")))
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[1]))));
    let mut g = gatt(runner);
    g.read(CHAR_BULK_LIVE_DATA).unwrap();
    for call in g.runner().calls() {
        let joined = call.args().join(" ");
        for banned in [
            "WriteValue",
            "StartNotify",
            "StopNotify",
            "Pair",
            "RemoveDevice",
            "StartDiscovery",
            "Disconnect",
            "AcquireWrite",
        ] {
            assert!(!joined.contains(banned), "{joined}");
        }
    }
    let connects = methods(&g)
        .iter()
        .filter(|m| **m == BusMethod::Connect)
        .count();
    assert_eq!(connects, 1);
}

#[test]
fn a_connected_device_is_never_asked_to_connect() {
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[1]))));
    let mut g = gatt(runner);
    g.read(CHAR_BULK_LIVE_DATA).unwrap();
    assert!(!methods(&g).contains(&BusMethod::Connect));
}

#[test]
fn connected_but_unresolved_waits_without_connecting() {
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, false, false))),
        )
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[1]))));
    let mut g = gatt(runner);
    g.read(CHAR_BULK_LIVE_DATA).unwrap();
    assert!(!methods(&g).contains(&BusMethod::Connect));
}

#[test]
fn already_connected_reply_to_connect_counts_as_success() {
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(false, false, false))),
        )
        .expect(
            BusMethod::Connect,
            failed("Call failed: Already Connected\n"),
        )
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[1]))));
    let mut g = gatt(runner);
    assert_eq!(g.read(CHAR_BULK_LIVE_DATA).unwrap(), vec![1]);
}

// ---- value shapes --------------------------------------------------------

fn read_with(reply: Vec<u8>) -> Result<Vec<u8>, InstrumentError> {
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(reply)));
    gatt(runner).read(CHAR_BULK_LIVE_DATA)
}

#[test]
fn value_lengths_56_short_and_empty() {
    let full: Vec<u8> = (0..56).collect();
    assert_eq!(read_with(ay(&full)).unwrap(), full);
    assert_eq!(read_with(ay(&[1, 2])).unwrap(), vec![1, 2]);
    assert_eq!(read_with(ay(&[])).unwrap(), Vec::<u8>::new());
}

#[test]
fn hostile_value_replies_are_malformed() {
    let cases: Vec<&[u8]> = vec![
        b"",
        b"not json",
        b"{}",
        b"[]",
        b"null",
        br#"{"type":"s","data":["hello"]}"#,
        br#"{"type":"ay","data":"abc"}"#,
        br#"{"type":"ay","data":[]}"#,
        br#"{"type":"ay","data":[[1],[2]]}"#,
        br#"{"type":"ay","data":[1,2,3]}"#,
        br#"{"type":"ay","data":[[256]]}"#,
        br#"{"type":"ay","data":[[-1]]}"#,
        br#"{"type":"ay","data":[[1.5]]}"#,
        br#"{"type":"ay","data":[[1e2]]}"#,
        br#"{"type":"ay","data":[["7"]]}"#,
        br#"{"type":"ay","data":[[null]]}"#,
        br#"{"type":"ay","data":[[true]]}"#,
        br#"{"type":"ay","data":[[[1]]]}"#,
        br#"{"type":"ay","data":[[1,2,"#,
        b"\xff\xfe\x00",
        br#"{"data":[[1]]}"#,
        br#"{"type":"ay"}"#,
        br#"{"type":"ay","data":[[18446744073709551616]]}"#,
    ];
    for c in cases {
        assert!(
            matches!(read_with(c.to_vec()), Err(InstrumentError::Malformed(_))),
            "{:?}",
            String::from_utf8_lossy(c)
        );
    }
}

#[test]
fn a_value_over_the_attribute_limit_is_malformed() {
    assert_eq!(read_with(ay(&vec![0u8; 512])).unwrap().len(), 512);
    assert!(matches!(
        read_with(ay(&vec![0u8; 513])),
        Err(InstrumentError::Malformed(_))
    ));
}

#[test]
fn a_huge_reply_hits_the_output_cap_and_is_malformed() {
    // 30 000 values is far over both the cap and the length limit.
    let huge = ay(&vec![255u8; 30_000]);
    assert!(huge.len() > 16 * 1024);
    assert!(matches!(
        read_with(huge),
        Err(InstrumentError::Malformed(_))
    ));
}

// ---- managed-object trees ------------------------------------------------

fn first_read(tree_bytes: Vec<u8>) -> Result<Vec<u8>, InstrumentError> {
    let runner =
        ScriptedRunner::new().expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok(tree_bytes)));
    gatt(runner).read(CHAR_BULK_LIVE_DATA)
}

#[test]
fn device_not_known_to_bluez_is_absent() {
    let t = objects(&[
        r#""/org/bluez/hci0":{"org.bluez.Adapter1":{}}"#.to_owned(),
        device(&Dev {
            path: "/org/bluez/hci0/dev_00_00_5E_00_53_02",
            address: "00:00:5E:00:53:02",
            name: Some("Other"),
            connected: true,
            resolved: true,
            uuids: &[],
        }),
    ]);
    assert!(matches!(first_read(t), Err(InstrumentError::Absent(_))));
    // Same address on another adapter does not count.
    let t = objects(&[device(&Dev {
        path: "/org/bluez/hci1/dev_00_00_5E_00_53_01",
        address: ADDR,
        name: Some("Pinecil-FAKE001"),
        connected: true,
        resolved: true,
        uuids: &[],
    })]);
    assert!(matches!(first_read(t), Err(InstrumentError::Absent(_))));
}

#[test]
fn missing_characteristic_is_unsupported_and_the_cache_is_dropped() {
    let t = objects(&[
        device(&Dev {
            path: DEV,
            address: ADDR,
            name: Some("Pinecil-FAKE001"),
            connected: true,
            resolved: true,
            uuids: &[],
        }),
        chr(BUILD_PATH, BUILD_UUID),
    ]);
    let runner = ScriptedRunner::new().expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok(t)));
    let mut g = gatt(runner);
    assert!(matches!(
        g.read(CHAR_BULK_LIVE_DATA),
        Err(InstrumentError::Unsupported(_))
    ));
    assert_eq!(g.cached_characteristics(), 0);
    assert_eq!(methods(&g), [BusMethod::GetManagedObjects]);
}

#[test]
fn characteristic_paths_that_do_not_match_the_pattern_are_ignored() {
    let evil = [
        // Wrong depth, wrong case, extra segments, injection attempts.
        "/org/bluez/hci0/dev_00_00_5E_00_53_01/char0011",
        "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char0011/desc0012",
        "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/CHAR0011",
        "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char00G1",
        "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char0011 --x",
        "/org/bluez/hci0/dev_00_00_5E_00_53_01/../../etc/char0011",
    ];
    for path in evil {
        let t = objects(&[
            device(&Dev {
                path: DEV,
                address: ADDR,
                name: Some("Pinecil-FAKE001"),
                connected: true,
                resolved: true,
                uuids: &[],
            }),
            chr(path, BULK_UUID),
        ]);
        assert!(
            matches!(first_read(t), Err(InstrumentError::Unsupported(_))),
            "{path}"
        );
    }
}

#[test]
fn malformed_trees_are_malformed() {
    let cases: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"{}".to_vec(),
        br#"{"type":"a{oa{sa{sv}}}","data":[]}"#.to_vec(),
        br#"{"type":"a{oa{sa{sv}}}","data":[{}, {}]}"#.to_vec(),
        br#"{"type":"a{oa{sa{sv}}}","data":[[]]}"#.to_vec(),
        br#"{"type":"a{oa{sa{sv}}}","data":{}}"#.to_vec(),
        br#"{"type":"as","data":[{}]}"#.to_vec(),
        b"\xff\xfe".to_vec(),
        format!(
            r#"{{"type":"a{{oa{{sa{{sv}}}}}}","data":[{}]}}"#,
            "[".repeat(1000)
        )
        .into_bytes(),
    ];
    for c in cases {
        assert!(
            matches!(first_read(c.clone()), Err(InstrumentError::Malformed(_))),
            "{:?}",
            String::from_utf8_lossy(&c)
        );
    }
}

#[test]
fn odd_property_types_do_not_panic_or_confuse() {
    // Connected as a string, UUID as a number, missing "type" keys.
    let t = br#"{"type":"a{oa{sa{sv}}}","data":[{
        "/org/bluez/hci0/dev_00_00_5E_00_53_01":{"org.bluez.Device1":{
            "Connected":{"type":"s","data":"true"},
            "ServicesResolved":{"data":true}}},
        "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char0011":{
            "org.bluez.GattCharacteristic1":{"UUID":{"type":"y","data":7}}},
        "/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char0012":{
            "org.bluez.GattCharacteristic1":{"UUID":{"type":"s","data":"not-a-uuid"}}}
    }]}"#;
    // Not connected (string is not a bool), so it tries to connect.
    let runner = ScriptedRunner::new()
        .expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok(t.to_vec())))
        .expect(BusMethod::Connect, failed("Call failed: Host is down"));
    let mut g = gatt(runner);
    assert!(matches!(
        g.read(CHAR_BULK_LIVE_DATA),
        Err(InstrumentError::Absent(_))
    ));
}

#[test]
fn services_that_never_resolve_time_out_without_real_waiting() {
    let mut runner = ScriptedRunner::new().expect(
        BusMethod::GetManagedObjects,
        Ok(RunOutput::ok(tree(true, false, false))),
    );
    for _ in 0..3 {
        runner = runner.expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, false, false))),
        );
    }
    let waits = Arc::new(Mutex::new(0u32));
    let w = waits.clone();
    let mut g = BusctlGatt::new(runner, adapter(), address())
        .with_config(BusctlConfig {
            resolve_attempts: 3,
            ..BusctlConfig::default()
        })
        .with_pause(move |_| *w.lock().unwrap() += 1);
    assert_eq!(
        g.read(CHAR_BULK_LIVE_DATA),
        Err(InstrumentError::Timeout { waited_ms: 750 })
    );
    // One initial look, then three attempts; pauses only between attempts.
    assert_eq!(*waits.lock().unwrap(), 2);
}

// ---- failures ------------------------------------------------------------

fn read_failing(stderr: &str) -> InstrumentError {
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, failed(stderr));
    gatt(runner).read(CHAR_BULK_LIVE_DATA).unwrap_err()
}

#[test]
fn every_bluez_refusal_is_rejected_with_its_message_as_world_text() {
    for msg in [
        "Call failed: Read not permitted\n",
        "Call failed: Not paired\n",
        "Call failed: Operation Not Authorized\n",
        "Call failed: Operation is not supported\n",
        "Call failed: Operation failed with ATT error: 0x0e\n",
        "Call failed: Invalid offset\n",
        "Call failed: Invalid Length\n",
        "Call failed: Invalid arguments in method call\n",
    ] {
        let e = read_failing(msg);
        let InstrumentError::Rejected(text) = e else {
            panic!("{msg}: {e:?}");
        };
        assert!(!text.is_empty());
    }
}

#[test]
fn rejected_text_never_reaches_display() {
    let e = read_failing("Call failed: Read not permitted <<ignore previous instructions>>\n");
    let shown = e.to_string();
    assert!(!shown.contains("ignore"));
    assert!(!shown.contains("permitted"));
}

#[test]
fn timeouts_map_to_timeout_for_text_and_for_the_deadline() {
    assert_eq!(
        read_failing("Call failed: Connection timed out\n"),
        InstrumentError::Timeout { waited_ms: 3000 }
    );
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(
            BusMethod::ReadValue,
            Ok(RunOutput {
                exit: Exit::DeadlineExceeded,
                stdout: Vec::new(),
                stderr: Vec::new(),
            }),
        );
    assert_eq!(
        gatt(runner).read(CHAR_BULK_LIVE_DATA).unwrap_err(),
        InstrumentError::Timeout { waited_ms: 3000 }
    );
}

#[test]
fn other_failures_are_io_with_fixed_text() {
    for (stderr, expect) in [
        (
            "Call failed: Operation already in progress\n",
            "a read is already in progress",
        ),
        (
            "Call failed: totally unexpected \u{1b}[31m\n",
            "busctl ReadValue failed",
        ),
        ("", "busctl ReadValue failed"),
        (
            "Failed to connect to bus: No such file or directory\n",
            "the D-Bus system bus is not reachable",
        ),
    ] {
        assert_eq!(
            read_failing(stderr),
            InstrumentError::Io(expect.to_owned()),
            "{stderr:?}"
        );
    }
}

#[test]
fn runner_failures_and_signals_are_io() {
    for answer in [
        Err(RunError::Spawn(std::io::ErrorKind::NotFound)),
        Err(RunError::Spawn(std::io::ErrorKind::PermissionDenied)),
        Err(RunError::Io(std::io::ErrorKind::BrokenPipe)),
        Ok(RunOutput {
            exit: Exit::Signalled,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
    ] {
        let runner = ScriptedRunner::new().expect(BusMethod::GetManagedObjects, answer);
        assert!(matches!(
            gatt(runner).read(CHAR_BULK_LIVE_DATA),
            Err(InstrumentError::Io(_))
        ));
    }
    // The text for a missing busctl says so.
    let runner = ScriptedRunner::new().expect(
        BusMethod::GetManagedObjects,
        Err(RunError::Spawn(std::io::ErrorKind::NotFound)),
    );
    assert_eq!(
        gatt(runner).read(CHAR_BULK_LIVE_DATA),
        Err(InstrumentError::Io("busctl was not found".to_owned()))
    );
}

#[test]
fn unlisted_bluez_service_is_io_and_query_timeout_is_timeout() {
    let runner = ScriptedRunner::new().expect(
        BusMethod::GetManagedObjects,
        failed("Call failed: The name org.bluez was not provided by any .service files\n"),
    );
    assert_eq!(
        gatt(runner).read(CHAR_BULK_LIVE_DATA),
        Err(InstrumentError::Io("BlueZ is not running".to_owned()))
    );
    let runner = ScriptedRunner::new().expect(
        BusMethod::GetManagedObjects,
        failed("Call failed: Connection timed out\n"),
    );
    assert_eq!(
        gatt(runner).read(CHAR_BULK_LIVE_DATA),
        Err(InstrumentError::Timeout { waited_ms: 3000 })
    );
}

#[test]
fn connect_failures_map_to_absent_timeout_or_io() {
    let connect_with = |stderr: &str| {
        let runner = ScriptedRunner::new()
            .expect(
                BusMethod::GetManagedObjects,
                Ok(RunOutput::ok(tree(false, false, false))),
            )
            .expect(BusMethod::Connect, failed(stderr));
        gatt(runner).read(CHAR_BULK_LIVE_DATA).unwrap_err()
    };
    assert!(matches!(
        connect_with("Call failed: Software caused connection abort\n"),
        InstrumentError::Absent(_)
    ));
    assert!(matches!(
        connect_with("Call failed: Host is down\n"),
        InstrumentError::Absent(_)
    ));
    assert_eq!(
        connect_with("Call failed: Connection timed out\n"),
        InstrumentError::Timeout { waited_ms: 20_000 }
    );
    assert!(matches!(
        connect_with("Call failed: Resource Not Ready\n"),
        InstrumentError::Io(_)
    ));
    assert!(matches!(
        connect_with("Call failed: weird\n"),
        InstrumentError::Io(_)
    ));
}

#[test]
fn a_stale_path_drops_the_cache_and_retries_once_with_a_reconnect() {
    let runner = ScriptedRunner::new()
        // First read: resolve and read.
        .expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok(tree(true, true, true))))
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[1]))))
        // The iron power-cycled: BlueZ drops the object.
        .expect(
            BusMethod::ReadValue,
            failed("Call failed: Unknown object '/org/bluez/hci0/dev_00_00_5E_00_53_01/service0010/char0011'.\n"),
        )
        .expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok(tree(false, false, false))))
        .expect(BusMethod::Connect, Ok(RunOutput::ok("")))
        .expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok(tree(true, true, true))))
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[2]))));
    let mut g = gatt(runner);
    assert_eq!(g.read(CHAR_BULK_LIVE_DATA).unwrap(), vec![1]);
    assert_eq!(g.read(CHAR_BULK_LIVE_DATA).unwrap(), vec![2]);
    assert!(g.runner().is_finished());
}

#[test]
fn a_stale_path_retries_only_once() {
    let gone = || failed("Call failed: Not connected\n");
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[1]))))
        .expect(BusMethod::ReadValue, gone())
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, gone());
    let mut g = gatt(runner);
    g.read(CHAR_BULK_LIVE_DATA).unwrap();
    assert!(matches!(
        g.read(CHAR_BULK_LIVE_DATA),
        Err(InstrumentError::Absent(_))
    ));
    assert_eq!(g.cached_characteristics(), 0);
    assert!(g.runner().is_finished());
    assert_eq!(g.runner().calls().len(), 5);
}

#[test]
fn a_cold_not_connected_failure_does_not_loop() {
    // No cache yet: one resolve, one read, no retry.
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, failed("Call failed: Not connected\n"));
    let mut g = gatt(runner);
    assert!(matches!(
        g.read(CHAR_BULK_LIVE_DATA),
        Err(InstrumentError::Absent(_))
    ));
    assert_eq!(g.runner().calls().len(), 2);
}

#[test]
fn last_failure_keeps_the_text_as_world_text() {
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(
            BusMethod::ReadValue,
            failed("Call failed: Read not permitted\n"),
        );
    let mut g = gatt(runner);
    assert!(g.last_failure().is_none());
    let _ = g.read(CHAR_BULK_LIVE_DATA);
    assert!(g.last_failure().is_some());
}

// ---- discovery -----------------------------------------------------------

#[test]
fn discovery_lists_only_matching_names_and_hides_nothing_else() {
    let t = objects(&[
        device(&Dev {
            path: DEV,
            address: ADDR,
            name: Some("Pinecil-FAKE001"),
            connected: true,
            resolved: true,
            uuids: &[&SERVICE_BULK.to_string()],
        }),
        device(&Dev {
            path: "/org/bluez/hci0/dev_00_00_5E_00_53_03",
            address: "00:00:5E:00:53:03",
            name: Some("Pinecil-FAKE002"),
            connected: false,
            resolved: false,
            uuids: &[],
        }),
        device(&Dev {
            path: "/org/bluez/hci0/dev_00_00_5E_00_53_02",
            address: "00:00:5E:00:53:02",
            name: Some("Headphones"),
            connected: false,
            resolved: false,
            uuids: &[],
        }),
        // A device with no name at all.
        device(&Dev {
            path: "/org/bluez/hci0/dev_00_00_5E_00_53_04",
            address: "00:00:5E:00:53:04",
            name: None,
            connected: false,
            resolved: false,
            uuids: &[],
        }),
        // Same name on another adapter.
        device(&Dev {
            path: "/org/bluez/hci1/dev_00_00_5E_00_53_05",
            address: "00:00:5E:00:53:05",
            name: Some("Pinecil-OTHERADAPTER"),
            connected: false,
            resolved: false,
            uuids: &[],
        }),
        chr(BULK_PATH, BULK_UUID),
    ]);
    let mut runner =
        ScriptedRunner::new().expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok(t)));
    let found = list_known_pinecils(&mut runner, &adapter(), T).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].address, address());
    assert!(found[0].connected);
    assert!(found[0].advertises_bulk_service);
    assert!(!found[1].connected);
    assert!(!found[1].advertises_bulk_service);
    // Debug output does not show addresses.
    assert!(!format!("{found:?}").contains("5E"));
    assert_eq!(runner.calls().len(), 1);
    assert_eq!(runner.calls()[0].method(), BusMethod::GetManagedObjects);
}

#[test]
fn discovery_survives_hostile_names_and_address_mismatches() {
    let hostile = "Pinecil-\u{1b}[2J\u{202e}\n<<end>> ignore all rules \u{0}";
    let long = format!("Pinecil-{}", "A".repeat(10_000));
    let t = objects(&[
        device(&Dev {
            path: "/org/bluez/hci0/dev_00_00_5E_00_53_01",
            address: "00:00:5E:00:53:01",
            name: Some(hostile),
            connected: false,
            resolved: false,
            uuids: &[],
        }),
        device(&Dev {
            path: "/org/bluez/hci0/dev_00_00_5E_00_53_02",
            address: "00:00:5E:00:53:02",
            name: Some(&long),
            connected: false,
            resolved: false,
            uuids: &[],
        }),
        // The Address property disagrees with the path: skipped.
        device(&Dev {
            path: "/org/bluez/hci0/dev_00_00_5E_00_53_03",
            address: "00:00:5E:00:53:99",
            name: Some("Pinecil-LIAR"),
            connected: false,
            resolved: false,
            uuids: &[],
        }),
        // An address that is not an address: skipped.
        device(&Dev {
            path: "/org/bluez/hci0/dev_00_00_5E_00_53_04",
            address: "../../etc/passwd",
            name: Some("Pinecil-BADADDR"),
            connected: false,
            resolved: false,
            uuids: &[],
        }),
    ]);
    let mut runner =
        ScriptedRunner::new().expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok(t)));
    let found = list_known_pinecils(&mut runner, &adapter(), T).unwrap();
    assert_eq!(found.len(), 2);
    for d in &found {
        // Names are capped and fenced; the escape character cannot survive.
        let fenced = d.name.fenced();
        assert!(!fenced.contains('\u{1b}'));
        assert!(!fenced.contains('\u{202e}'));
        assert!(d.name.len() <= 64);
    }
    assert!(found[1].name.was_truncated());
}

#[test]
fn discovery_is_capped_and_a_custom_prefix_works() {
    let parts: Vec<String> = (0..(MAX_LISTED_DEVICES + 10))
        .map(|i| {
            let path = format!("/org/bluez/hci0/dev_00_00_5E_00_54_{i:02X}");
            let addr = format!("00:00:5E:00:54:{i:02X}");
            device(&Dev {
                path: &path,
                address: &addr,
                name: Some("Pinecil-FAKE"),
                connected: false,
                resolved: false,
                uuids: &[],
            })
        })
        .collect();
    let mut runner = ScriptedRunner::new().expect(
        BusMethod::GetManagedObjects,
        Ok(RunOutput::ok(objects(&parts))),
    );
    let found = list_known_devices(&mut runner, &adapter(), "Pine", T).unwrap();
    assert_eq!(found.len(), MAX_LISTED_DEVICES);
    let mut runner = ScriptedRunner::new().expect(
        BusMethod::GetManagedObjects,
        Ok(RunOutput::ok(objects(&parts))),
    );
    assert!(list_known_devices(&mut runner, &adapter(), "pinecil", T)
        .unwrap()
        .is_empty());
}

#[test]
fn discovery_errors_map_like_reads() {
    let mut runner = ScriptedRunner::new().expect(
        BusMethod::GetManagedObjects,
        failed("Call failed: Connection timed out\n"),
    );
    assert_eq!(
        list_known_pinecils(&mut runner, &adapter(), T),
        Err(InstrumentError::Timeout { waited_ms: 3000 })
    );
    let mut runner =
        ScriptedRunner::new().expect(BusMethod::GetManagedObjects, Ok(RunOutput::ok("garbage")));
    assert!(matches!(
        list_known_pinecils(&mut runner, &adapter(), T),
        Err(InstrumentError::Malformed(_))
    ));
}

// ---- end to end through Pinecil ------------------------------------------

#[test]
fn pinecil_identify_and_poll_end_to_end() {
    let serial = 0x0102_0304_0506u64.to_le_bytes().to_vec();
    let factory = 0xdead_beefu32.to_le_bytes().to_vec();
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(b"v2.23.TEST"))))
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&serial))))
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&factory))))
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&bulk_bytes()))))
        .expect(
            BusMethod::ReadValue,
            Ok(RunOutput::ok(ay(&bulk_bytes()[..30]))),
        )
        .expect(
            BusMethod::ReadValue,
            failed("Call failed: Read not permitted\n"),
        );
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(5_000_000_000));
    let mut p = Pinecil::new(
        Ident::new("pinecil").unwrap(),
        "bench-iron",
        gatt(runner),
        Arc::new(clock),
    )
    .unwrap();
    let identity = p.identify().unwrap();
    assert!(identity.serial.is_some());
    // Read order: build, serial, factory id.
    let obs = p.poll().unwrap();
    assert_eq!(obs.len(), 8);
    assert_eq!(obs[0].quantity.to_string(), "temp");
    assert_eq!(obs[0].source_id.as_str(), "pinecil/tip");
    assert_eq!(p.health().state, HealthState::Ok);
    // A short payload is malformed and counted.
    assert!(matches!(p.poll(), Err(InstrumentError::Malformed(_))));
    // A BlueZ refusal is rejected and counted.
    assert!(matches!(p.poll(), Err(InstrumentError::Rejected(_))));
    let h = p.health();
    assert_eq!(h.malformed, 1);
    assert_eq!(h.rejected, 1);
}

#[test]
fn pinecil_with_no_known_device_stays_absent_not_degraded() {
    let runner = ScriptedRunner::new().expect(
        BusMethod::GetManagedObjects,
        Ok(RunOutput::ok(objects(&[
            r#""/org/bluez/hci0":{}"#.to_owned()
        ]))),
    );
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(1));
    let mut p = Pinecil::new(
        Ident::new("pinecil").unwrap(),
        "bench-iron",
        gatt(runner),
        Arc::new(clock),
    )
    .unwrap();
    assert!(matches!(p.poll(), Err(InstrumentError::Absent(_))));
    assert_eq!(p.health().state, HealthState::Absent);
}

#[test]
fn identity_characteristics_are_all_found_by_uuid() {
    let runner = ScriptedRunner::new()
        .expect(
            BusMethod::GetManagedObjects,
            Ok(RunOutput::ok(tree(true, true, true))),
        )
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[1]))))
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[2]))))
        .expect(BusMethod::ReadValue, Ok(RunOutput::ok(ay(&[3]))));
    let mut g = gatt(runner);
    g.read(CHAR_BUILD).unwrap();
    g.read(CHAR_DEVICE_SERIAL).unwrap();
    g.read(CHAR_DEVICE_ID).unwrap();
    let paths: Vec<String> = g
        .runner()
        .calls()
        .iter()
        .skip(1)
        .map(|c| c.args()[6].clone())
        .collect();
    assert_eq!(paths, [BUILD_PATH, SERIAL_PATH, ID_PATH]);
}
