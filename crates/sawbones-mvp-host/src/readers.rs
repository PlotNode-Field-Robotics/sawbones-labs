//! Every reader the host builds, built here and nowhere else, and every
//! channel, quantity and unit name the host relies on. When the readers'
//! constructors change, this is the one module that follows them.
//!
//! Serial ports are opened only through `sawbones-serial`: the meter with
//! [`Port`] (it must ask SCPI questions), the radar with [`ListenPort`]
//! (receive only, opened read-only, so the kernel refuses a write too).
//! Readers are given the instrument's operator label as their endpoint,
//! never the port path, so provenance carries no by-id name.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use sawbones_brain::{BrainHealth, BrainRoots};
use sawbones_instrument::sysfs::{find_by_name, SysfsDir};
use sawbones_instrument::{Clock, InstrumentError, Link, ListenLink, TimeSource};
use sawbones_ld2410::Ld2410;
use sawbones_powerz::Km003c;
use sawbones_reading::{Ident, UtcNanos};
use sawbones_serial::{ListenPort, Port, SerialSettings};
use sawbones_sysfs_sensors::{Dht22, Ds18b20, KionixAccel, Sht45, SHT4X_DRIVER_NAME};
use sawbones_xdm1241::Xdm1241;

use crate::config::{Endpoint, InstrumentConfig, Kind};
use crate::host::{Driver, Opener};

/// The power meter's bus voltage channel (`<id>/vbus`).
pub const CHANNEL_VBUS: &str = "vbus";
/// The power meter's bus current channel (`<id>/ibus`).
pub const CHANNEL_IBUS: &str = "ibus";
/// The unit of volts.
pub const UNIT_VOLT: &str = "V";
/// The unit of amps.
pub const UNIT_AMP: &str = "A";

/// A shared clock handed to readers that take a clock by value. Clones read
/// the same clock.
#[derive(Clone)]
pub struct SharedClock(pub Arc<dyn Clock>);

impl std::fmt::Debug for SharedClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedClock")
    }
}

impl Clock for SharedClock {
    fn now(&self) -> UtcNanos {
        self.0.now()
    }

    fn source(&self) -> TimeSource {
        self.0.source()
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

/// The meter's reader over `link`.
///
/// # Errors
///
/// The reader's refusal of `id`.
pub fn meter<L: Link + 'static>(
    id: Ident,
    label: &str,
    link: L,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    Ok(Driver::Configurable(Box::new(Xdm1241::new(
        link,
        SharedClock(Arc::clone(clock)),
        id,
        label,
    )?)))
}

/// The radar's reader over a receive-only `link`.
///
/// # Errors
///
/// The reader's refusal of `id`.
pub fn radar<L: ListenLink + 'static>(
    id: Ident,
    label: &str,
    link: L,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    Ok(Driver::Plain(Box::new(Ld2410::new(
        id,
        label,
        link,
        Box::new(SharedClock(Arc::clone(clock))),
    )?)))
}

/// A sysfs or brain reader for `config`, found afresh in its directory.
///
/// # Errors
///
/// [`InstrumentError::Absent`] when discovery finds nothing, and the
/// reader's refusal of `id`.
pub fn sysfs_reader(
    config: &InstrumentConfig,
    clock: &Arc<dyn Clock>,
) -> Result<Driver, InstrumentError> {
    let id: Ident = config.id.clone();
    let endpoint = &config.endpoint;
    Ok(match config.kind {
        Kind::Km003c => Driver::Plain(Box::new(Km003c::new(
            sysfs_dir(endpoint, sawbones_powerz::HWMON_NAME)?,
            id,
            SharedClock(Arc::clone(clock)),
        )?)),
        Kind::Sht45 => Driver::Plain(Box::new(Sht45::new(
            id,
            sysfs_dir(endpoint, SHT4X_DRIVER_NAME)?,
            Arc::clone(clock),
        )?)),
        Kind::Ds18b20 => Driver::Plain(Box::new(Ds18b20::new(
            id,
            sysfs_dir(endpoint, "")?,
            Arc::clone(clock),
        )?)),
        Kind::Dht22 => Driver::Plain(Box::new(Dht22::new(
            id,
            sysfs_dir(endpoint, "")?,
            Arc::clone(clock),
        )?)),
        Kind::Accel => Driver::Plain(Box::new(KionixAccel::new(
            id,
            sysfs_dir(endpoint, "")?,
            Arc::clone(clock),
        )?)),
        Kind::Brain => match endpoint {
            Endpoint::Roots { sys, proc } => Driver::Plain(Box::new(BrainHealth::new(
                id,
                BrainRoots::new(sys, proc),
                Arc::clone(clock),
            )?)),
            _ => return Err(InstrumentError::Unsupported("not a roots endpoint")),
        },
        Kind::Xdm1241 | Kind::Ld2410 => return Err(InstrumentError::Unsupported("a serial kind")),
    })
}

/// Builds the reader for one instrument on real hardware. Every call opens
/// afresh, so a replugged port or a renumbered directory is found again.
fn open(config: &InstrumentConfig, clock: &Arc<dyn Clock>) -> Result<Driver, InstrumentError> {
    match config.kind {
        Kind::Xdm1241 => {
            let (path, settings) = serial(&config.endpoint)?;
            let port = Port::open(&path, &settings)?;
            meter(config.id.clone(), &config.label, port, clock)
        }
        Kind::Ld2410 => {
            let (path, settings) = serial(&config.endpoint)?;
            let port = ListenPort::open(&path, &settings)?;
            radar(config.id.clone(), &config.label, port, clock)
        }
        _ => sysfs_reader(config, clock),
    }
}

/// The opener for one instrument on real hardware.
#[must_use]
pub fn real_opener(config: &InstrumentConfig, clock: Arc<dyn Clock>) -> Opener {
    let config = config.clone();
    Box::new(move || open(&config, &clock))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_instrument::ManualClock;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sawbones-mvp-host-open-{tag}-{}",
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
            "[[instrument]]\nid = \"meter\"\nkind = \"xdm1241\"\nport = \"/nonexistent/sawbones-test-port\"\n\
             [[instrument]]\nid = \"radar\"\nkind = \"ld2410\"\nport = \"/nonexistent/sawbones-test-port\"",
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
            "[[instrument]]\nid = \"meter\"\nkind = \"xdm1241\"\nport = \"{}\"",
            file.display()
        );
        let config = crate::config::parse(&text).unwrap();
        let mut opener = real_opener(&config.instruments[0], clock());
        let err = opener().unwrap_err();
        assert!(matches!(err, InstrumentError::Io(_)), "{err:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sysfs_kinds_open_without_reading_and_discovery_failures_are_absent() {
        let root = scratch("sysfs");
        let text = format!(
            "[[instrument]]\nid = \"p\"\nkind = \"km003c\"\ndiscover = \"{0}\"\n\
             [[instrument]]\nid = \"s\"\nkind = \"sht45\"\nsysfs = \"{0}/x\"\n\
             [[instrument]]\nid = \"d\"\nkind = \"ds18b20\"\nsysfs = \"{0}/y\"\n\
             [[instrument]]\nid = \"h\"\nkind = \"dht22\"\nsysfs = \"{0}/z\"\n\
             [[instrument]]\nid = \"a\"\nkind = \"accel\"\nsysfs = \"{0}/w\"\n\
             [[instrument]]\nid = \"b\"\nkind = \"brain\"\nsys_root = \"{0}\"\nproc_root = \"{0}\"",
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
