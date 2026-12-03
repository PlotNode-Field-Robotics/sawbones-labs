//! Finding sensors under `/sys`. Every function takes its directory, so tests
//! use a fake tree.

use std::fs;
use std::path::Path;

use sawbones_instrument::sysfs::{find_by_name, SysfsDir};
use sawbones_instrument::{vocab, InstrumentError};
use sawbones_reading::Ident;

use crate::accel::ACCEL_DRIVER_NAMES;
use crate::dht22::DHT_NAME_PREFIX;
use crate::sht45::SHT4X_DRIVER_NAME;

/// Where the kernel lists 1-Wire devices.
pub const W1_DEVICES_DIR: &str = "/sys/bus/w1/devices";
/// Where the kernel lists hwmon devices.
pub const HWMON_CLASS_DIR: &str = "/sys/class/hwmon";
/// Where the kernel lists IIO devices.
pub const IIO_DEVICES_DIR: &str = "/sys/bus/iio/devices";

/// Whether a directory name is a DS18B20 id as the kernel writes it: `28-`
/// and twelve lowercase hex digits (family code, 48-bit serial).
pub fn is_ds18b20_dir_name(name: &str) -> bool {
    name.strip_prefix("28-").is_some_and(|serial| {
        serial.len() == 12
            && serial
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Every DS18B20 directory under `devices_dir`, sorted by name. Entries that
/// are not directories, or whose names are not exactly `28-` plus twelve hex
/// digits (including `w1_bus_master1`), are skipped. A missing directory
/// gives an empty list.
pub fn discover_ds18b20(devices_dir: &Path) -> Vec<SysfsDir> {
    let Ok(entries) = fs::read_dir(devices_dir) else {
        return Vec::new();
    };
    let mut found: Vec<SysfsDir> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().is_some_and(is_ds18b20_dir_name))
        .filter(|e| e.path().is_dir())
        .map(|e| SysfsDir::new(e.path()))
        .collect();
    found.sort_by(|a, b| a.path().cmp(b.path()));
    found
}

/// The default instrument id for the DS18B20 at `index` in the sorted list
/// [`discover_ds18b20`] returns: `ds18b20-0`, `ds18b20-1`, and so on. The id
/// never holds the probe's serial.
///
/// The order is the sorted directory order, so it changes when a probe is
/// added or removed. The host should pin each probe's id in its
/// configuration once the probes are labelled.
pub fn ds18b20_default_id(index: usize) -> Result<Ident, InstrumentError> {
    let id = Ident::new(&format!("ds18b20-{index}")).map_err(|_| InstrumentError::InvalidId)?;
    vocab::check_instrument_id(&id)?;
    Ok(id)
}

/// Every hwmon directory whose driver name is `sht4x`, in path order.
pub fn discover_sht4x(class_dir: &Path) -> Vec<SysfsDir> {
    find_by_name(class_dir, SHT4X_DRIVER_NAME)
}

fn find_iio(devices_dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<SysfsDir> {
    let Ok(entries) = fs::read_dir(devices_dir) else {
        return Vec::new();
    };
    let mut found: Vec<SysfsDir> = entries
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("iio:device"))
        })
        .map(|e| SysfsDir::new(e.path()))
        .filter(|d| d.read_trimmed("name").is_ok_and(|n| keep(&n)))
        .collect();
    found.sort_by(|a, b| a.path().cmp(b.path()));
    found
}

/// Every IIO device (`iio:device*`) whose name starts with `dht11`.
pub fn discover_dht22(devices_dir: &Path) -> Vec<SysfsDir> {
    find_iio(devices_dir, |n| n.starts_with(DHT_NAME_PREFIX))
}

/// Every IIO device (`iio:device*`) whose name is one of
/// [`ACCEL_DRIVER_NAMES`].
pub fn discover_accelerometers(devices_dir: &Path) -> Vec<SysfsDir> {
    find_iio(devices_dir, |n| ACCEL_DRIVER_NAMES.contains(&n))
}
