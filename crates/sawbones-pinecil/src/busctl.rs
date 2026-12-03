//! A [`GattSource`] that reads through BlueZ with the `busctl` tool.
//!
//! # What it does
//!
//! 1. `GetManagedObjects` (one call, cached) finds the device's object and
//!    the object path of each characteristic by UUID.
//! 2. If the device is not connected, `Connect` (below), then a short wait
//!    for BlueZ to resolve the device's services.
//! 3. `ReadValue` with an empty options dictionary reads one characteristic.
//!    BlueZ issues a long read for it (its source calls
//!    `bt_gatt_client_read_long_value`), so the 56-byte bulk payload comes
//!    back whole. Whether the real iron agrees is to verify.
//!
//! # What it never does
//!
//! It never calls `WriteValue`, `StartNotify`, `StopNotify`, any pairing
//! method, `RemoveDevice` or `StartDiscovery`. The command type
//! ([`BusCommand`](crate::BusCommand)) has no constructor for them.
//!
//! **`Connect` is the one state-changing call.** It asks BlueZ to open a
//! Bluetooth link to the one device whose address the operator configured,
//! and only when BlueZ reports that device as not connected. It changes
//! nothing on the iron's settings, and it is the same thing a phone does.
//! The link is left open for later reads; this backend does not disconnect.
//!
//! # Facts and where they come from
//!
//! - `ReadValue` takes `a{sv}` options (`offset` is a `uint16`); errors are
//!   `org.bluez.Error.Failed`, `InProgress`, `NotPermitted`, `NotAuthorized`,
//!   `InvalidOffset`, `NotSupported`:
//!   <https://github.com/bluez/bluez/blob/master/doc/org.bluez.GattCharacteristic.rst>
//! - `Device1` has `Connect`, `Connected`, `ServicesResolved`, `Name`,
//!   `Alias`, `Address`, `UUIDs`:
//!   <https://github.com/bluez/bluez/blob/master/doc/org.bluez.Device.rst>
//! - Services live under `<device path>/serviceNNNN`:
//!   <https://github.com/bluez/bluez/blob/master/doc/org.bluez.GattService.rst>
//!   and characteristics under `<service path>/charNNNN` (BlueZ
//!   `src/gatt-client.c`, which formats both with `%04x`).
//! - `GetManagedObjects` is `org.freedesktop.DBus.ObjectManager`, reply type
//!   `a{oa{sa{sv}}}`:
//!   <https://dbus.freedesktop.org/doc/dbus-specification.html#standard-interfaces-objectmanager>
//! - `busctl call`, `get-property`, `--json=short`, `--timeout=`, `--system`:
//!   <https://www.freedesktop.org/software/systemd/man/latest/busctl.html>
//! - Confirmed by running systemd 255 `busctl` against a small stand-in
//!   D-Bus service (not BlueZ): `call ... ReadValue 'a{sv}' 0` sends an empty
//!   options dictionary; a byte-array reply prints as
//!   `{"type":"ay","data":[[0,1,2]]}` (the reply arguments are an outer
//!   array); an empty array as `{"type":"ay","data":[[]]}`; a dictionary
//!   variant as `{"Name":{"type":"s","data":"..."}}`; a failed call prints
//!   `Call failed: <message>` on stderr and exits 1, **without the D-Bus
//!   error name**; a timeout prints `Call failed: Connection timed out`.
//!   Because the error name is not printed, failures are classified by their
//!   message text (see [`BusctlGatt`] errors below). The wording of BlueZ's
//!   own messages is from its source (`Read not permitted`, `Not paired`,
//!   `Not connected`, `Operation failed with ATT error: 0x..`) and is to
//!   verify against the installed BlueZ version.
//!
//! # Errors
//!
//! | Situation | [`InstrumentError`] |
//! |---|---|
//! | Device not in BlueZ's list, or `Connect` fails because it is unreachable | `Absent` |
//! | Characteristic object gone or "Not connected" on read | `Absent`, after one reconnect try |
//! | Device does not expose the characteristic | `Unsupported` |
//! | `busctl` timeout, deadline passed, or services not resolved in time | `Timeout` |
//! | BlueZ refusal (not permitted, not paired, not authorised, ATT error) | `Rejected` with the message as `WorldText` |
//! | `busctl` missing, bus unreachable, any other failure | `Io` with fixed text |
//! | Output that is not the expected JSON, or an out-of-range byte | `Malformed` |
//!
//! The last stderr text of a failed call is kept as a
//! [`WorldText`] and available from [`BusctlGatt::last_failure`]; it is never
//! put into an error `Display` string.

use std::collections::BTreeMap;
use std::time::Duration;

use sawbones_instrument::{InstrumentError, RAW_TEXT_MAX_BYTES};
use sawbones_reading::WorldText;
use serde_json::Value;

use crate::address::{AdapterName, BluetoothAddress};
use crate::runner::{BusCommand, CommandRunner, Exit, RunLimits, RunOutput};
use crate::{GattSource, Uuid128};

/// Most bytes of a characteristic value accepted: the ATT maximum attribute
/// length (512), Bluetooth Core Specification Vol 3 Part F 3.2.9.
pub const MAX_VALUE_BYTES: usize = 512;

/// Most stdout bytes kept from `GetManagedObjects`.
const MANAGED_OBJECTS_MAX_BYTES: usize = 1024 * 1024;
/// Most stdout bytes kept from `ReadValue` (a 512-byte value prints as
/// about 2 KiB of JSON; this leaves a wide margin and still stops a flood).
const READ_VALUE_MAX_BYTES: usize = 16 * 1024;
/// Most stdout bytes kept from `Connect` (it prints nothing).
const CONNECT_MAX_BYTES: usize = 1024;
/// Extra wall-clock time, over `busctl`'s own timeout, before the process is
/// killed.
const DEADLINE_GRACE: Duration = Duration::from_secs(2);
/// Most characteristic objects looked at under one device.
const MAX_CHARACTERISTICS: usize = 256;

/// Timing and retry settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusctlConfig {
    /// `busctl --timeout` for `GetManagedObjects` and `ReadValue`. Default 3 s.
    pub call_timeout: Duration,
    /// `busctl --timeout` for `Connect`. Default 20 s: a Bluetooth Low Energy
    /// connection to a sleeping or distant device can take a while (to tune).
    pub connect_timeout: Duration,
    /// How many times to look for resolved services after connecting.
    /// Default 8.
    pub resolve_attempts: u32,
    /// Wait between those looks. Default 250 ms.
    pub resolve_pause: Duration,
}

impl Default for BusctlConfig {
    fn default() -> Self {
        Self {
            call_timeout: Duration::from_secs(3),
            connect_timeout: Duration::from_secs(20),
            resolve_attempts: 8,
            resolve_pause: Duration::from_millis(250),
        }
    }
}

/// Which call a failure came from; it decides how its message is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Query,
    Read,
    Connect,
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn secs_ceil(d: Duration) -> Duration {
    Duration::from_secs(d.as_secs() + u64::from(d.subsec_nanos() > 0).max(u64::from(d.is_zero())))
}

fn malformed(bytes: &[u8]) -> InstrumentError {
    InstrumentError::Malformed(WorldText::from_bytes_lossy(bytes, RAW_TEXT_MAX_BYTES))
}

/// Runs one command and turns every way it can fail into an
/// [`InstrumentError`]. `failure_text` receives the stderr text of a failed
/// call. Returns stdout of a successful call.
pub(crate) fn execute<R: CommandRunner>(
    runner: &mut R,
    command: &BusCommand,
    max_stdout_bytes: usize,
    timeout: Duration,
    phase: Phase,
    failure_text: &mut Option<WorldText>,
) -> Result<Vec<u8>, InstrumentError> {
    let wait_ms = ms(secs_ceil(timeout));
    let limits = RunLimits {
        max_stdout_bytes,
        deadline: secs_ceil(timeout) + DEADLINE_GRACE,
    };
    let out: RunOutput = match runner.run(command, &limits) {
        Ok(o) => o,
        Err(crate::runner::RunError::Spawn(std::io::ErrorKind::NotFound)) => {
            return Err(InstrumentError::Io("busctl was not found".to_owned()))
        }
        Err(_) => return Err(InstrumentError::Io("could not run busctl".to_owned())),
    };
    match out.exit {
        Exit::DeadlineExceeded => Err(InstrumentError::Timeout { waited_ms: wait_ms }),
        Exit::OutputCapExceeded => Err(malformed(&out.stdout)),
        Exit::Signalled => Err(InstrumentError::Io(
            "busctl was ended by a signal".to_owned(),
        )),
        Exit::Code(0) => Ok(out.stdout),
        Exit::Code(_) => {
            *failure_text = Some(WorldText::from_bytes_lossy(&out.stderr, RAW_TEXT_MAX_BYTES));
            match classify_failure(&out.stderr, phase, wait_ms) {
                Failure::Error(e) => Err(e),
                Failure::AlreadyConnected => Ok(Vec::new()),
            }
        }
    }
}

enum Failure {
    Error(InstrumentError),
    AlreadyConnected,
}

/// Reads a failed call's stderr. The text is outside text: it is only
/// compared against fixed fragments, never copied into a message, except as
/// the `WorldText` of a `Rejected`.
fn classify_failure(stderr: &[u8], phase: Phase, wait_ms: u64) -> Failure {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
    let timed_out = has(&["timed out", "timeout was reached"]);
    let io = |m: &str| Failure::Error(InstrumentError::Io(m.to_owned()));
    let rejected = || {
        Failure::Error(InstrumentError::Rejected(WorldText::from_bytes_lossy(
            stderr,
            RAW_TEXT_MAX_BYTES,
        )))
    };
    if has(&[
        "failed to connect to bus",
        "no such file or directory",
        "permission denied",
    ]) {
        return io("the D-Bus system bus is not reachable");
    }
    match phase {
        Phase::Query => {
            if timed_out {
                Failure::Error(InstrumentError::Timeout { waited_ms: wait_ms })
            } else if has(&[
                "not provided by any .service",
                "not activatable",
                "service unknown",
            ]) {
                io("BlueZ is not running")
            } else {
                io("busctl could not list BlueZ objects")
            }
        }
        Phase::Read => {
            if timed_out {
                Failure::Error(InstrumentError::Timeout { waited_ms: wait_ms })
            } else if has(&[
                "unknown object",
                "not connected",
                "no such object",
                "unknown interface",
                "does not understand",
            ]) {
                Failure::Error(InstrumentError::Absent(
                    "characteristic is not available; the device is not connected".to_owned(),
                ))
            } else if has(&[
                "not permitted",
                "not paired",
                "not authorized",
                "not supported",
                "att error",
                "invalid offset",
                "invalid length",
                "invalid arguments",
            ]) {
                rejected()
            } else if has(&["in progress"]) {
                io("a read is already in progress")
            } else {
                io("busctl ReadValue failed")
            }
        }
        Phase::Connect => {
            if has(&["already connected"]) {
                Failure::AlreadyConnected
            } else if has(&[
                "host is down",
                "connection abort",
                "unreachable",
                "page timeout",
                "no route",
                "unknown object",
                "not available",
            ]) {
                Failure::Error(InstrumentError::Absent(
                    "the device did not connect; it may be out of range".to_owned(),
                ))
            } else if timed_out {
                Failure::Error(InstrumentError::Timeout { waited_ms: wait_ms })
            } else if has(&["in progress"]) {
                io("a connection attempt is already in progress")
            } else if has(&["not ready"]) {
                io("the Bluetooth adapter is not ready")
            } else {
                io("busctl Connect failed")
            }
        }
    }
}

// ----- JSON parsing -------------------------------------------------------

/// The object map of a `GetManagedObjects` reply:
/// `{"type":"a{oa{sa{sv}}}","data":[{ "<path>": { "<interface>": { "<prop>":
/// {"type":..,"data":..} } } }]}`.
pub(crate) fn managed_objects(
    stdout: &[u8],
) -> Result<serde_json::Map<String, Value>, InstrumentError> {
    let value: Value = serde_json::from_slice(stdout).map_err(|_| malformed(stdout))?;
    let Value::Object(mut root) = value else {
        return Err(malformed(stdout));
    };
    if root.get("type").and_then(Value::as_str) != Some("a{oa{sa{sv}}}") {
        return Err(malformed(stdout));
    }
    let Some(Value::Array(mut data)) = root.remove("data") else {
        return Err(malformed(stdout));
    };
    if data.len() != 1 {
        return Err(malformed(stdout));
    }
    match data.pop() {
        Some(Value::Object(objects)) => Ok(objects),
        _ => Err(malformed(stdout)),
    }
}

/// The `data` of a property variant, if the property is there and typed.
fn prop<'a>(props: &'a Value, name: &str) -> Option<&'a Value> {
    let p = props.get(name)?;
    p.get("type")?;
    p.get("data")
}

fn string_prop<'a>(props: &'a Value, name: &str) -> Option<&'a str> {
    prop(props, name)?.as_str()
}

fn bool_prop(props: &Value, name: &str) -> bool {
    prop(props, name).and_then(Value::as_bool).unwrap_or(false)
}

/// What BlueZ currently says about one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceSnapshot {
    pub(crate) connected: bool,
    pub(crate) services_resolved: bool,
    /// Characteristic UUID to object path. Where two services expose the
    /// same UUID, the lowest path wins.
    pub(crate) characteristics: BTreeMap<Uuid128, String>,
}

fn is_hex4(s: &str) -> bool {
    s.len() == 4 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `rest` (what follows `<device path>/`) is exactly
/// `serviceNNNN/charNNNN`, with `NNNN` four lower-case hexadecimal digits.
fn is_characteristic_suffix(rest: &str) -> bool {
    let mut parts = rest.split('/');
    let (Some(service), Some(chr), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    service.strip_prefix("service").is_some_and(is_hex4)
        && chr.strip_prefix("char").is_some_and(is_hex4)
}

/// Finds the device and its characteristics in a `GetManagedObjects` reply.
/// `Ok(None)`: BlueZ does not know the device.
pub(crate) fn parse_device_snapshot(
    stdout: &[u8],
    adapter: &AdapterName,
    address: &BluetoothAddress,
) -> Result<Option<DeviceSnapshot>, InstrumentError> {
    let objects = managed_objects(stdout)?;
    let device_path = adapter.device_path(address);
    let Some(device_props) = objects
        .get(&device_path)
        .and_then(|ifaces| ifaces.get("org.bluez.Device1"))
    else {
        return Ok(None);
    };
    let prefix = format!("{device_path}/");
    let mut characteristics = BTreeMap::new();
    for (path, ifaces) in &objects {
        let Some(rest) = path.strip_prefix(&prefix) else {
            continue;
        };
        if !is_characteristic_suffix(rest) {
            continue;
        }
        let Some(props) = ifaces.get("org.bluez.GattCharacteristic1") else {
            continue;
        };
        let Some(uuid) = string_prop(props, "UUID").and_then(|u| Uuid128::parse(u).ok()) else {
            continue;
        };
        if characteristics.len() >= MAX_CHARACTERISTICS {
            break;
        }
        characteristics.entry(uuid).or_insert_with(|| path.clone());
    }
    Ok(Some(DeviceSnapshot {
        connected: bool_prop(device_props, "Connected"),
        services_resolved: bool_prop(device_props, "ServicesResolved"),
        characteristics,
    }))
}

/// Parses a `ReadValue` reply: `{"type":"ay","data":[[b0,b1,...]]}`.
pub(crate) fn parse_read_value(stdout: &[u8]) -> Result<Vec<u8>, InstrumentError> {
    let value: Value = serde_json::from_slice(stdout).map_err(|_| malformed(stdout))?;
    if value.get("type").and_then(Value::as_str) != Some("ay") {
        return Err(malformed(stdout));
    }
    let outer = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed(stdout))?;
    let [Value::Array(items)] = outer.as_slice() else {
        return Err(malformed(stdout));
    };
    if items.len() > MAX_VALUE_BYTES {
        return Err(malformed(stdout));
    }
    items
        .iter()
        .map(|v| {
            v.as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| malformed(stdout))
        })
        .collect()
}

// ----- the backend --------------------------------------------------------

/// A [`GattSource`] for one device, through `busctl` and BlueZ. See the
/// module notes for what it calls, what it never calls and how failures map.
pub struct BusctlGatt<R: CommandRunner> {
    runner: R,
    adapter: AdapterName,
    address: BluetoothAddress,
    device_path: String,
    config: BusctlConfig,
    pause: Box<dyn FnMut(Duration) + Send>,
    cache: Option<BTreeMap<Uuid128, String>>,
    last_failure: Option<WorldText>,
}

impl<R: CommandRunner> BusctlGatt<R> {
    /// A backend for the device at `address` on `adapter`, with default
    /// timing. Waits between service-resolution looks use the real clock
    /// (`std::thread::sleep`); replace with [`BusctlGatt::with_pause`] in
    /// tests.
    pub fn new(runner: R, adapter: AdapterName, address: BluetoothAddress) -> Self {
        let device_path = adapter.device_path(&address);
        Self {
            runner,
            adapter,
            address,
            device_path,
            config: BusctlConfig::default(),
            pause: Box::new(std::thread::sleep),
            cache: None,
            last_failure: None,
        }
    }

    /// Replaces the timing settings.
    pub fn with_config(mut self, config: BusctlConfig) -> Self {
        self.config = config;
        self
    }

    /// Replaces how the backend waits between looks for resolved services.
    pub fn with_pause(mut self, pause: impl FnMut(Duration) + Send + 'static) -> Self {
        self.pause = Box::new(pause);
        self
    }

    /// The device address this backend reads from (private data).
    pub fn address(&self) -> &BluetoothAddress {
        &self.address
    }

    /// The adapter it uses.
    pub fn adapter(&self) -> &AdapterName {
        &self.adapter
    }

    /// The stderr text of the most recent failed `busctl` call, as outside
    /// text, for diagnostics.
    pub fn last_failure(&self) -> Option<&WorldText> {
        self.last_failure.as_ref()
    }

    /// How many characteristic paths are cached (zero until the first
    /// successful lookup, and again after any failure that drops the cache).
    pub fn cached_characteristics(&self) -> usize {
        self.cache.as_ref().map_or(0, BTreeMap::len)
    }

    /// The runner, for inspection in tests.
    pub fn runner(&self) -> &R {
        &self.runner
    }

    fn snapshot(&mut self) -> Result<Option<DeviceSnapshot>, InstrumentError> {
        let out = execute(
            &mut self.runner,
            &BusCommand::get_managed_objects(self.config.call_timeout),
            MANAGED_OBJECTS_MAX_BYTES,
            self.config.call_timeout,
            Phase::Query,
            &mut self.last_failure,
        )?;
        parse_device_snapshot(&out, &self.adapter, &self.address)
    }

    fn connect(&mut self) -> Result<(), InstrumentError> {
        execute(
            &mut self.runner,
            &BusCommand::connect(&self.device_path, self.config.connect_timeout),
            CONNECT_MAX_BYTES,
            self.config.connect_timeout,
            Phase::Connect,
            &mut self.last_failure,
        )
        .map(|_| ())
    }

    /// Looks until the device is connected and its services are resolved.
    fn wait_resolved(&mut self) -> Result<DeviceSnapshot, InstrumentError> {
        let attempts = self.config.resolve_attempts.max(1);
        for attempt in 0..attempts {
            match self.snapshot()? {
                None => {
                    return Err(InstrumentError::Absent(
                        "the device is not known to BlueZ".to_owned(),
                    ))
                }
                Some(s) if s.connected && s.services_resolved => return Ok(s),
                Some(_) => {}
            }
            if attempt + 1 < attempts {
                (self.pause)(self.config.resolve_pause);
            }
        }
        Err(InstrumentError::Timeout {
            waited_ms: ms(self.config.resolve_pause).saturating_mul(u64::from(attempts)),
        })
    }

    /// Fills the cache: finds the device, connects it if needed, waits for
    /// service resolution.
    fn resolve(&mut self) -> Result<(), InstrumentError> {
        let Some(first) = self.snapshot()? else {
            return Err(InstrumentError::Absent(
                "the device is not known to BlueZ".to_owned(),
            ));
        };
        let settled = if !first.connected {
            self.connect()?;
            self.wait_resolved()?
        } else if !first.services_resolved {
            self.wait_resolved()?
        } else {
            first
        };
        self.cache = Some(settled.characteristics);
        Ok(())
    }

    fn read_once(&mut self, characteristic: Uuid128) -> Result<Vec<u8>, InstrumentError> {
        if self.cache.is_none() {
            self.resolve()?;
        }
        let path = self
            .cache
            .as_ref()
            .and_then(|c| c.get(&characteristic))
            .cloned();
        let Some(path) = path else {
            // Services may have changed: look again next time.
            self.cache = None;
            return Err(InstrumentError::Unsupported(
                "the device does not expose this characteristic",
            ));
        };
        let result = execute(
            &mut self.runner,
            &BusCommand::read_value(&path, self.config.call_timeout),
            READ_VALUE_MAX_BYTES,
            self.config.call_timeout,
            Phase::Read,
            &mut self.last_failure,
        )
        .and_then(|out| parse_read_value(&out));
        if matches!(result, Err(InstrumentError::Absent(_))) {
            self.cache = None;
        }
        result
    }
}

impl<R: CommandRunner> GattSource for BusctlGatt<R> {
    /// Reads one characteristic. If the cached path turns out stale (the
    /// device went away or reconnected), the cache is dropped and the lookup,
    /// connect and read are tried once more.
    fn read(&mut self, characteristic: Uuid128) -> Result<Vec<u8>, InstrumentError> {
        let had_cache = self.cache.is_some();
        match self.read_once(characteristic) {
            Err(InstrumentError::Absent(_)) if had_cache => self.read_once(characteristic),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characteristic_suffixes_are_strict() {
        assert!(is_characteristic_suffix("service0010/char0011"));
        for bad in [
            "",
            "service0010",
            "service0010/char0011/desc0012",
            "service0010/char001",
            "service0010/char00111",
            "service0010/char001G",
            "service0010/CHAR0011",
            "Service0010/char0011",
            "service0010//char0011",
            "service0010/char0011/",
            "../service0010/char0011",
            "service0010/char0011 ",
            "service00\u{ff11}0/char0011",
        ] {
            assert!(!is_characteristic_suffix(bad), "{bad:?}");
        }
    }

    #[test]
    fn read_value_parser_bounds() {
        let ok = br#"{"type":"ay","data":[[1,2,255]]}"#;
        assert_eq!(parse_read_value(ok).unwrap(), vec![1, 2, 255]);
        assert_eq!(
            parse_read_value(br#"{"type":"ay","data":[[]]}"#).unwrap(),
            Vec::<u8>::new()
        );
        let full = format!(
            r#"{{"type":"ay","data":[[{}]]}}"#,
            vec!["7"; MAX_VALUE_BYTES].join(",")
        );
        assert_eq!(
            parse_read_value(full.as_bytes()).unwrap().len(),
            MAX_VALUE_BYTES
        );
        let over = format!(
            r#"{{"type":"ay","data":[[{}]]}}"#,
            vec!["7"; MAX_VALUE_BYTES + 1].join(",")
        );
        assert!(matches!(
            parse_read_value(over.as_bytes()),
            Err(InstrumentError::Malformed(_))
        ));
    }

    #[test]
    fn failure_classes_by_phase() {
        let err = |text: &str, phase| match classify_failure(text.as_bytes(), phase, 3000) {
            Failure::Error(e) => e,
            Failure::AlreadyConnected => panic!("unexpected success"),
        };
        assert!(matches!(
            err("Call failed: Connection timed out", Phase::Read),
            InstrumentError::Timeout { waited_ms: 3000 }
        ));
        assert!(matches!(
            err("Call failed: Not connected", Phase::Read),
            InstrumentError::Absent(_)
        ));
        assert!(matches!(
            err("Call failed: Read not permitted", Phase::Read),
            InstrumentError::Rejected(_)
        ));
        assert!(matches!(
            err("Call failed: something else entirely", Phase::Read),
            InstrumentError::Io(_)
        ));
        assert!(matches!(
            err("Call failed: Host is down", Phase::Connect),
            InstrumentError::Absent(_)
        ));
        assert!(matches!(
            err(
                "Failed to connect to bus: No such file or directory",
                Phase::Query
            ),
            InstrumentError::Io(_)
        ));
        assert!(matches!(
            classify_failure(b"Call failed: Already Connected", Phase::Connect, 1),
            Failure::AlreadyConnected
        ));
        // "Already connected" means nothing outside the connect phase.
        assert!(matches!(
            err("Call failed: Already Connected", Phase::Read),
            InstrumentError::Io(_)
        ));
    }
}
