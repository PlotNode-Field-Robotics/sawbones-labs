//! Every reader the host builds, built here and nowhere else, and every
//! channel, quantity and unit name the host relies on. When the readers'
//! constructors change, this is the one module that follows them.
//!
//! Every reader takes the same shape (the bench MVP conventions, rule 5):
//! `new(id, endpoint label, <link, directory or source>, Arc<dyn Clock>)`.
//! The endpoint is always the instrument's operator label, never a port
//! path, a sysfs path that holds a serial (the DS18B20's) or a Bluetooth
//! address. Serial ports are opened only through `sawbones-serial`: the
//! meter with [`Port`] (it must ask SCPI questions), the radar with
//! [`ListenPort`] (receive only, opened read-only, so the kernel refuses a
//! write too), both renamed to the label with `with_label`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sawbones_brain::{BrainHealth, BrainRoots};
use sawbones_instrument::sysfs::{find_by_name, SysfsDir};
use sawbones_instrument::{vocab, Clock, ConfigEffect, InstrumentError, Link, ListenLink};
use sawbones_ld2410::Ld2410;
use sawbones_netcheck::{
    CommandLine, CommandRunner, Interface, NetCheck, ProcessRunner as NetRunner, Program, RunError,
    RunLimits, RunOutput,
};
use sawbones_pinecil::{BulkData, BusctlGatt, GattSource, Pinecil, ProcessRunner};
use sawbones_powerz::{Channel as PowerChannel, Km003c};
use sawbones_reading::{Ident, Observation};
use sawbones_serial::{ListenPort, Port, SerialSettings};
use sawbones_serial_tap::LineSettings;
use sawbones_sysfs_sensors::{Dht22, Ds18b20, KionixAccel, Sht45, SHT4X_DRIVER_NAME};
#[cfg(feature = "in-process-meter")]
use sawbones_xdm1241::{ChannelStatus, Function, Settings, Xdm1241};

use sawbones_driver_host::{
    Admission, AdmittedDriver, HostLink, LinkSet, RemoteConfig, RemoteInstrument, ScpiMeterTable,
    SpawnSpec,
};
use sawbones_instrument::InstrumentKind;

#[cfg(feature = "in-process-meter")]
use crate::config::TempUnit;
use crate::config::{DriverEntry, Endpoint, InstrumentConfig, Kind};
use crate::host::{Driver, IronReader, MeterReader, Opener};
use crate::taps::{self, HostTap, TapSettings};

/// The power meter's bus voltage channel (`<id>/vbus`).
pub const CHANNEL_VBUS: &str = PowerChannel::Vbus.name();
/// The power meter's bus current channel (`<id>/ibus`).
pub const CHANNEL_IBUS: &str = PowerChannel::Ibus.name();
/// The unit of volts.
pub const UNIT_VOLT: &str = vocab::unit::VOLT;
/// The unit of amps.
pub const UNIT_AMP: &str = vocab::unit::AMPERE;

impl<G: GattSource> IronReader for Pinecil<G> {
    fn poll_bulk(&mut self) -> Result<(BulkData, Vec<Observation>), InstrumentError> {
        Pinecil::poll_bulk(self)
    }
}

/// The one directory under `class_dir` whose driver `name` is `name`.
///
/// # Errors
///
/// [`InstrumentError::Absent`] when none matches, and
/// [`InstrumentError::Unsupported`] when more than one does: the operator
/// must then name the directory with `sysfs`.
pub fn discover_one(class_dir: &Path, name: &str) -> Result<SysfsDir, InstrumentError> {
    let mut found = find_by_name(class_dir, name);
    match found.len() {
        0 => Err(InstrumentError::Absent(format!(
            "no {name} device under {}",
            class_dir.display()
        ))),
        1 => Ok(found.remove(0)),
        _ => Err(InstrumentError::Unsupported(
            "more than one device matches; name its directory with 'sysfs'",
        )),
    }
}

fn sysfs_dir(endpoint: &Endpoint, driver_name: &str) -> Result<SysfsDir, InstrumentError> {
    match endpoint {
        Endpoint::Sysfs(dir) => Ok(SysfsDir::new(dir)),
        Endpoint::Discover(class) => discover_one(class, driver_name),
        _ => Err(InstrumentError::Unsupported("not a sysfs endpoint")),
    }
}

fn serial(endpoint: &Endpoint) -> Result<(PathBuf, SerialSettings), InstrumentError> {
    match endpoint {
        Endpoint::Serial { port, line } => Ok((
            port.clone(),
            SerialSettings::parse(line)
                .map_err(|_| InstrumentError::Unsupported("line settings"))?,
        )),
        _ => Err(InstrumentError::Unsupported("not a serial endpoint")),
    }
}

#[cfg(feature = "in-process-meter")]
impl<L: Link> MeterReader for Xdm1241<L> {
    /// From the last poll's main display function. A poll in which the
    /// function changed is treated as unknown: the function it names is
    /// the one before the dial moved. So is a reader whose last poll did not
    /// read the main display at all, even if a function change has been
    /// confirmed since: only a successful poll makes the dial known (#332).
    fn dial_effect(&self) -> Option<ConfigEffect> {
        let report = self.last_poll();
        if report.primary == ChannelStatus::FunctionChanged
            || report.primary == ChannelStatus::NotRead
        {
            return None;
        }
        report.function.map(Function::effect)
    }
}

/// The driver-backed meter answers the dial question from the function the
/// driver reported at its last poll, classified by the signed manifest.
impl MeterReader for RemoteInstrument {
    fn dial_effect(&self) -> Option<ConfigEffect> {
        RemoteInstrument::dial_effect(self)
    }
}

/// The socket of the root spawner (`saw-driver-spawn`, #534 step 2a). A
/// constant: the daemon has no direct-spawn mode.
pub const DRIVER_SPAWNER_SOCKET: &str = "/run/saw-driver-spawn/spawn.sock";

/// The meter as a driver program: the daemon holds the serial port and passes
/// bytes; the program is admitted by hash, started by the spawner as its own
/// user, and every write passes the SCPI safety table.
///
/// # Errors
///
/// The driver is not admitted (a file is missing or does not hash to the
/// signed value), the safety table does not load, or the id is refused.
pub fn driver_meter<L: Link + Send + 'static>(
    config: &InstrumentConfig,
    entry: &DriverEntry,
    endpoint: &str,
    link: L,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    let admitted = AdmittedDriver::load(&Admission {
        name: entry.name.clone(),
        version: entry.version.clone(),
        exe_path: entry.exe.clone(),
        exe_sha256: entry.exe_sha256.clone(),
        manifest_path: entry.manifest.clone(),
        manifest_sha256: entry.manifest_sha256.clone(),
    })
    .map_err(|e| InstrumentError::Io(format!("driver not admitted: {e}")))?;
    let table = ScpiMeterTable::builtin()
        .map_err(|e| InstrumentError::Io(format!("driver safety table: {e}")))?;
    let mut remote = RemoteConfig::new(
        config.id.clone(),
        InstrumentKind::Multimeter,
        Arc::new(admitted),
        SpawnSpec {
            // Unused in spawner mode: the spawner owns the launcher.
            launcher: PathBuf::from("/nonexistent"),
            work_dir: PathBuf::from("/"),
            args: Vec::new(),
            spawner_socket: Some(PathBuf::from(DRIVER_SPAWNER_SOCKET)),
        },
        LinkSet::new().with("port", HostLink::Serial(Box::new(link))),
    );
    remote.limits.startup_deadline = Duration::from_secs(15);
    remote.limits.request_deadline = Duration::from_secs(10);
    remote.write_check = Box::new(table);
    remote.clock = Arc::clone(clock);
    remote
        .settings
        .insert("endpoint".to_owned(), endpoint.to_owned());
    if let Some(unit) = config.temp_unit {
        remote
            .settings
            .insert("temp_unit".to_owned(), unit.spelling().to_owned());
    }
    Ok(Driver::Configurable(Box::new(RemoteInstrument::new(
        remote,
    )?)))
}

/// The meter's in-process reader over `link`, with the operator's
/// temperature unit. Built only with the `in-process-meter` feature (the
/// simulated world and the tests); the Pi build runs the meter as a driver.
///
/// # Errors
///
/// The reader's refusal of the id.
#[cfg(feature = "in-process-meter")]
pub fn meter<L: Link + 'static>(
    config: &InstrumentConfig,
    endpoint: &str,
    link: L,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    let settings = Settings {
        temp_unit: config
            .temp_unit
            .map(|TempUnit::Celsius| sawbones_xdm1241::TempUnit::Celsius),
        ..Settings::default()
    };
    Ok(Driver::Configurable(Box::new(
        Xdm1241::new(config.id.clone(), endpoint, link, Arc::clone(clock))?.with_settings(settings),
    )))
}

/// The radar's reader over a receive-only `link`.
///
/// # Errors
///
/// The reader's refusal of the id.
pub fn radar<L: ListenLink + 'static>(
    config: &InstrumentConfig,
    endpoint: &str,
    link: L,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    Ok(Driver::Plain(Box::new(Ld2410::new(
        config.id.clone(),
        endpoint,
        link,
        Arc::clone(clock),
    )?)))
}

/// The settings of a tap entry, or `None` for any other endpoint.
fn tap_settings(endpoint: &Endpoint) -> Result<TapSettings, InstrumentError> {
    match endpoint {
        Endpoint::Tap {
            line,
            max_seconds,
            max_bytes,
            ..
        } => Ok(TapSettings {
            line: line
                .parse::<LineSettings>()
                .map_err(|_| InstrumentError::Unsupported("line settings"))?,
            max_duration: std::time::Duration::from_secs(*max_seconds),
            max_bytes: *max_bytes,
        }),
        _ => Err(InstrumentError::Unsupported("not a tap endpoint")),
    }
}

/// A listen-only tap's reader over a receive-only `link`, recording to
/// `out`. It serves counters only; see [`crate::taps`].
///
/// # Errors
///
/// The reader's refusal of the id, a refused endpoint, or a capture
/// header that cannot be written.
pub fn serial_tap<L: ListenLink + 'static, W: std::io::Write + 'static>(
    config: &InstrumentConfig,
    endpoint: &str,
    link: L,
    out: W,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    let settings = tap_settings(&config.endpoint)?;
    Ok(Driver::Tap(Box::new(HostTap::new(
        config.id.clone(),
        &config.label,
        endpoint,
        &settings,
        link,
        out,
        clock,
    )?)))
}

/// A runner that runs `ethtool -S <interface>` and nothing else. Whatever
/// is behind it, an acting command (a cable test, `iperf3`, a Wi-Fi scan,
/// any other `ethtool` call) is refused before it reaches `inner`.
#[derive(Debug)]
pub struct PassiveOnly<R: CommandRunner> {
    inner: R,
    interface: Interface,
}

impl<R: CommandRunner> PassiveOnly<R> {
    /// `inner`, restricted to the statistics read on `interface`.
    pub fn new(inner: R, interface: Interface) -> Self {
        PassiveOnly { inner, interface }
    }

    /// The runner behind the restriction, for tests.
    pub fn inner(&self) -> &R {
        &self.inner
    }
}

impl<R: CommandRunner> CommandRunner for PassiveOnly<R> {
    fn run(&mut self, command: &CommandLine, limits: &RunLimits) -> Result<RunOutput, RunError> {
        let passive = command.program() == Program::Ethtool
            && command.args() == ["-S", self.interface.as_str()];
        if !passive {
            return Err(RunError::NotAllowed(command.program().name()));
        }
        self.inner.run(command, limits)
    }
}

/// The channel names a network check may serve: the two link readings and
/// the standard kernel network counters, as compiled constants. Anything
/// else `ethtool -S` prints is the driver's own text and is dropped (and
/// counted), so no driver-chosen name becomes a channel, a source id or an
/// outbox key.
pub const NET_CHANNELS: [&str; 24] = [
    "link_speed",
    "carrier",
    "rx_packets",
    "tx_packets",
    "rx_bytes",
    "tx_bytes",
    "rx_errors",
    "tx_errors",
    "rx_dropped",
    "tx_dropped",
    "multicast",
    "collisions",
    "rx_length_errors",
    "rx_over_errors",
    "rx_crc_errors",
    "rx_frame_errors",
    "rx_fifo_errors",
    "rx_missed_errors",
    "tx_aborted_errors",
    "tx_carrier_errors",
    "tx_fifo_errors",
    "tx_heartbeat_errors",
    "tx_window_errors",
    "rx_long_length_errors",
];

/// The channel that counts what was dropped.
pub const NET_DROPPED_CHANNEL: &str = "counters_dropped";

/// A network check that serves only host-minted channel names.
struct MintedNames<I: sawbones_instrument::Instrument> {
    inner: I,
    dropped: u64,
}

impl<I: sawbones_instrument::Instrument> sawbones_instrument::Instrument for MintedNames<I> {
    fn id(&self) -> &sawbones_reading::Ident {
        self.inner.id()
    }

    fn kind(&self) -> sawbones_instrument::InstrumentKind {
        self.inner.kind()
    }

    fn identify(&mut self) -> Result<sawbones_instrument::Identity, InstrumentError> {
        self.inner.identify()
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        let all = self.inner.poll()?;
        let template = all.first().cloned();
        let prefix = format!("{}/", self.inner.id());
        let mut kept = Vec::new();
        for mut o in all {
            let minted = o
                .source_id
                .as_str()
                .strip_prefix(&prefix)
                .and_then(|name| NET_CHANNELS.iter().find(|k| **k == name));
            match minted {
                Some(name) => {
                    o.source_id = vocab::source_id(self.inner.id(), name)?;
                    kept.push(o);
                }
                None => self.dropped = self.dropped.saturating_add(1),
            }
        }
        if let Some(mut t) = template {
            t.source_id = vocab::source_id(self.inner.id(), NET_DROPPED_CHANNEL)?;
            t.quantity = sawbones_reading::Ident::new(vocab::quantity::COUNT)
                .map_err(|_| InstrumentError::InvalidId)?;
            t.value = sawbones_reading::DecimalValue::parse(&self.dropped.to_string())
                .map_err(|_| InstrumentError::Unsupported("counter is not a decimal"))?;
            t.unit = None;
            t.unit_basis = sawbones_reading::UnitBasis::Unknown;
            kept.push(t);
        }
        Ok(kept)
    }

    fn health(&self) -> sawbones_instrument::Health {
        self.inner.health()
    }
}

/// The passive network checks on `interface`, read under `net_root`, with
/// commands run by `runner`. Only the [`Instrument`](sawbones_instrument::Instrument)
/// side of the check is handed to the host, so the acting methods
/// (`cable_test`, `iperf`, an active `wifi_survey`) cannot be called, and
/// `runner` is wrapped in [`PassiveOnly`] besides.
///
/// # Errors
///
/// The reader's refusal of the id.
pub fn netcheck<R: CommandRunner + 'static>(
    config: &InstrumentConfig,
    interface: &Interface,
    net_root: &Path,
    runner: R,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    let check = NetCheck::new(
        config.id.clone(),
        config.label.as_str(),
        interface.clone(),
        PassiveOnly::new(runner, interface.clone()),
        Arc::clone(clock),
    )?
    .with_net_root(net_root);
    Ok(Driver::Plain(Box::new(MintedNames {
        inner: check,
        dropped: 0,
    })))
}

/// The Pinecil's reader over a Bluetooth `gatt` source. The endpoint is the
/// label; the address, if any, lives only inside `gatt`.
///
/// # Errors
///
/// The reader's refusal of the id or the label.
pub fn iron<G: GattSource + 'static>(
    config: &InstrumentConfig,
    gatt: G,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    Ok(Driver::Iron(Box::new(Pinecil::new(
        config.id.clone(),
        config.label.as_str(),
        gatt,
        Arc::clone(clock),
    )?)))
}

/// A sysfs or brain reader for `config`, its directory found afresh.
///
/// # Errors
///
/// [`InstrumentError::Absent`] when discovery finds nothing, and the
/// reader's refusal of the id.
pub fn sysfs_reader(
    config: &InstrumentConfig,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    let id: Ident = config.id.clone();
    let label = config.label.as_str();
    let endpoint = &config.endpoint;
    let clock = Arc::clone(clock);
    Ok(Driver::Plain(match config.kind {
        Kind::Km003c => Box::new(Km003c::new(
            id,
            label,
            sysfs_dir(endpoint, sawbones_powerz::HWMON_NAME)?,
            clock,
        )?),
        Kind::Sht45 => Box::new(Sht45::new(
            id,
            label,
            sysfs_dir(endpoint, SHT4X_DRIVER_NAME)?,
            clock,
        )?),
        Kind::Ds18b20 => Box::new(Ds18b20::new(id, label, sysfs_dir(endpoint, "")?, clock)?),
        Kind::Dht22 => Box::new(Dht22::new(id, label, sysfs_dir(endpoint, "")?, clock)?),
        Kind::Accel => Box::new(KionixAccel::new(
            id,
            label,
            sysfs_dir(endpoint, "")?,
            clock,
        )?),
        Kind::Brain => match endpoint {
            Endpoint::Roots { sys, proc } => Box::new(BrainHealth::new(
                id,
                label,
                BrainRoots::new(sys, proc),
                clock,
            )?),
            _ => return Err(InstrumentError::Unsupported("not a roots endpoint")),
        },
        Kind::Xdm1241 | Kind::Ld2410 | Kind::Pinecil | Kind::SerialTap | Kind::Netcheck => {
            return Err(InstrumentError::Unsupported("not a sysfs kind"))
        }
    }))
}

/// Builds the reader for one instrument on real hardware. Every call opens
/// afresh, so a replugged port or a renumbered directory is found again.
fn open(
    config: &InstrumentConfig,
    clock: &Arc<dyn Clock>,
    state: &mut TapState,
) -> Result<Driver, InstrumentError> {
    match (config.kind, &config.endpoint) {
        (Kind::SerialTap, Endpoint::Tap { port, .. }) => {
            let dir = state.dir.as_deref().ok_or(InstrumentError::Unsupported(
                "a serial tap needs --state-dir for its capture files",
            ))?;
            let line = SerialSettings::parse(&settings_text(&config.endpoint))
                .map_err(|_| InstrumentError::Unsupported("line settings"))?;
            // Every check that can refuse comes first: a refused tap never
            // opens the port. Then the port, then the file: no capture file
            // for a port that is absent.
            let capture_dir = taps::prepare_capture_dir(dir, state.files)?;
            let listen = ListenPort::open(port, &line)?.with_label(&config.label);
            let at = listen.endpoint().to_owned();
            let (file, _path) = taps::create_capture_file_in(&capture_dir, &config.id)?;
            state.files += 1;
            serial_tap(config, &at, listen, file, clock)
        }
        (
            Kind::Netcheck,
            Endpoint::Net {
                interface,
                net_root,
            },
        ) => netcheck(
            config,
            interface,
            net_root,
            // Only ethtool is even allowed a path: iperf3 and iw cannot be
            // started by this runner.
            NetRunner::new()
                .allow(Program::Ethtool, "/usr/sbin/ethtool")
                .unwrap_or_default(),
            clock,
        ),
        (Kind::Xdm1241, endpoint) => {
            let (path, settings) = serial(endpoint)?;
            let port = Port::open(&path, &settings)?.with_label(&config.label);
            let at = port.endpoint().to_owned();
            if let Some(entry) = &config.driver {
                return driver_meter(config, entry, &at, port, clock);
            }
            #[cfg(feature = "in-process-meter")]
            {
                meter(config, &at, port, clock)
            }
            #[cfg(not(feature = "in-process-meter"))]
            {
                Err(InstrumentError::Unsupported(
                    "the meter runs as a driver: add the driver_* keys to the instrument",
                ))
            }
        }
        (Kind::Ld2410, endpoint) => {
            let (path, settings) = serial(endpoint)?;
            let port = ListenPort::open(&path, &settings)?.with_label(&config.label);
            let at = port.endpoint().to_owned();
            radar(config, &at, port, clock)
        }
        (Kind::Pinecil, Endpoint::Bluetooth { adapter, address }) => iron(
            config,
            BusctlGatt::new(ProcessRunner::debian(), adapter.clone(), *address),
            clock,
        ),
        (Kind::Pinecil, _) => Err(InstrumentError::Unsupported("not a Bluetooth endpoint")),
        _ => sysfs_reader(config, clock),
    }
}

/// What a tap's opener keeps between opens.
#[derive(Debug, Default)]
struct TapState {
    dir: Option<PathBuf>,
    files: u32,
}

fn settings_text(endpoint: &Endpoint) -> String {
    match endpoint {
        Endpoint::Tap { line, .. } | Endpoint::Serial { line, .. } => line.clone(),
        _ => String::new(),
    }
}

/// The opener for one instrument on real hardware, with no state
/// directory: a serial tap cannot open without one.
#[must_use]
pub fn real_opener(config: &InstrumentConfig, clock: Arc<dyn Clock>) -> Opener {
    real_opener_in(config, clock, None)
}

/// The opener for one instrument on real hardware. `state_dir` is where a
/// serial tap writes its capture files (`captures/`).
#[must_use]
pub fn real_opener_in(
    config: &InstrumentConfig,
    clock: Arc<dyn Clock>,
    state_dir: Option<PathBuf>,
) -> Opener {
    let config = config.clone();
    let mut state = TapState {
        dir: state_dir,
        files: 0,
    };
    Box::new(move || open(&config, &clock, &mut state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_instrument::ManualClock;
    use sawbones_reading::UtcNanos;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sawbones-mvp-host-readers-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn clock() -> Arc<dyn Clock> {
        Arc::new(ManualClock::new(UtcNanos::from_unix_nanos(0)))
    }

    #[test]
    fn the_names_the_host_relies_on_match_the_readers() {
        assert_eq!(CHANNEL_VBUS, "vbus");
        assert_eq!(CHANNEL_IBUS, "ibus");
        assert_eq!(PowerChannel::Vbus.unit_symbol(), UNIT_VOLT);
        assert_eq!(PowerChannel::Ibus.unit_symbol(), UNIT_AMP);
    }

    #[test]
    fn discovery_needs_exactly_one_match() {
        let root = scratch("discover");
        assert!(matches!(
            discover_one(&root, "powerz"),
            Err(InstrumentError::Absent(_))
        ));
        for n in ["hwmon0", "hwmon1"] {
            std::fs::create_dir_all(root.join(n)).unwrap();
        }
        std::fs::write(root.join("hwmon0/name"), "powerz\n").unwrap();
        std::fs::write(root.join("hwmon1/name"), "cpu_thermal\n").unwrap();
        assert_eq!(
            discover_one(&root, "powerz").unwrap().path(),
            root.join("hwmon0")
        );
        std::fs::write(root.join("hwmon1/name"), "powerz\n").unwrap();
        assert!(matches!(
            discover_one(&root, "powerz"),
            Err(InstrumentError::Unsupported(_))
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_serial_port_is_absent_not_a_panic() {
        let config = crate::config::parse(
            "[[instrument]]\nid = \"meter\"\nkind = \"xdm1241\"\nport = \"/nonexistent/sawbones-test-port\"\nmark_set = \"2026-12-01\"\n\
             [[instrument]]\nid = \"radar\"\nkind = \"ld2410\"\nport = \"/nonexistent/sawbones-test-port-2\"\nmark_set = \"2026-12-01\"",
        )
        .unwrap();
        for c in &config.instruments {
            let mut opener = real_opener(c, clock());
            assert!(matches!(opener(), Err(InstrumentError::Absent(_))));
        }
    }

    #[test]
    fn a_regular_file_is_never_opened_as_a_port() {
        let root = scratch("notaport");
        let file = root.join("ttyFAKE");
        std::fs::write(&file, b"").unwrap();
        let text = format!(
            "[[instrument]]\nid = \"meter\"\nkind = \"xdm1241\"\nport = \"{}\"\nmark_set = \"2026-12-01\"",
            file.display()
        );
        let config = crate::config::parse(&text).unwrap();
        let mut opener = real_opener(&config.instruments[0], clock());
        let err = opener().unwrap_err();
        assert!(matches!(err, InstrumentError::Io(_)), "{err:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn readers_are_built_without_reading_and_discovery_failures_are_absent() {
        let root = scratch("sysfs");
        let text = format!(
            "[[instrument]]\nid = \"p\"\nkind = \"km003c\"\ndiscover = \"{0}\"\n\
             [[instrument]]\nid = \"s\"\nkind = \"sht45\"\nsysfs = \"{0}/x\"\n\
             [[instrument]]\nid = \"d\"\nkind = \"ds18b20\"\nsysfs = \"{0}/y\"\n\
             [[instrument]]\nid = \"h\"\nkind = \"dht22\"\nsysfs = \"{0}/z\"\n\
             [[instrument]]\nid = \"a\"\nkind = \"accel\"\nsysfs = \"{0}/w\"\n\
             [[instrument]]\nid = \"b\"\nkind = \"brain\"\nsys_root = \"{0}\"\nproc_root = \"{0}\"\n\
             [[instrument]]\nid = \"iron\"\nkind = \"pinecil\"\naddress = \"00:11:22:33:44:55\"",
            root.display()
        );
        let config = crate::config::parse(&text).unwrap();
        let mut openers: Vec<Opener> = config
            .instruments
            .iter()
            .map(|c| real_opener(c, clock()))
            .collect();
        assert!(matches!(openers[0](), Err(InstrumentError::Absent(_))));
        for o in &mut openers[1..] {
            assert!(o().is_ok(), "a reader is built before anything is read");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
