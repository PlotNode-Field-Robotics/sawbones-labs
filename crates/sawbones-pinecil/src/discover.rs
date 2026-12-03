//! Listing the devices BlueZ already knows, to find a Pinecil.
//!
//! This is one read-only `GetManagedObjects` call. It does not scan: BlueZ
//! only knows a device after its adapter has seen it advertise (for example
//! after `bluetoothctl scan on`, run by hand or by the host). Starting a scan
//! is a change to the adapter and is not done here.
//!
//! **Addresses are private data.** The owner's iron has a real address that
//! must not enter the repository, fixtures, logs or reports. Results carry it
//! as a [`BluetoothAddress`], whose `Debug` output hides it.
//!
//! Names are advertised by the device and are outside text. The prefix test
//! happens on the raw string before it is wrapped as [`WorldText`]; the name
//! is never used for anything else, and a device is also flagged when it
//! advertises the bulk service UUID, which is the better filter.

use std::time::Duration;

use sawbones_instrument::InstrumentError;
use sawbones_reading::WorldText;
use serde_json::Value;

use crate::address::{AdapterName, BluetoothAddress};
use crate::busctl::{execute, managed_objects, Phase};
use crate::runner::{BusCommand, CommandRunner};
use crate::SERVICE_BULK;

/// The name prefix a Pinecil advertises (`Pinecil-XXXXXXX`).
pub const PINECIL_NAME_PREFIX: &str = "Pinecil";

/// Most devices returned.
pub const MAX_LISTED_DEVICES: usize = 32;

/// Most bytes of a device name kept.
const NAME_MAX_BYTES: usize = 64;

/// A device BlueZ knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownDevice {
    /// Its address. Private data.
    pub address: BluetoothAddress,
    /// Its name or alias as advertised. Outside text.
    pub name: WorldText,
    /// Whether BlueZ reports it connected right now.
    pub connected: bool,
    /// Whether its advertised service list includes the Pinecil bulk service.
    pub advertises_bulk_service: bool,
}

/// Lists the devices on `adapter` whose name starts with `name_prefix`,
/// sorted by object path, at most [`MAX_LISTED_DEVICES`].
pub fn list_known_devices<R: CommandRunner>(
    runner: &mut R,
    adapter: &AdapterName,
    name_prefix: &str,
    timeout: Duration,
) -> Result<Vec<KnownDevice>, InstrumentError> {
    let mut ignored = None;
    let out = execute(
        runner,
        &BusCommand::get_managed_objects(timeout),
        1024 * 1024,
        timeout,
        Phase::Query,
        &mut ignored,
    )?;
    let objects = managed_objects(&out)?;
    let device_prefix = format!("{}/dev_", adapter.object_path());
    let mut found = Vec::new();
    for (path, ifaces) in &objects {
        let Some(rest) = path.strip_prefix(&device_prefix) else {
            continue;
        };
        // Only the device object itself, not its services.
        if rest.contains('/') {
            continue;
        }
        let Some(props) = ifaces.get("org.bluez.Device1") else {
            continue;
        };
        let text = |name: &str| -> Option<&str> {
            let p = props.get(name)?;
            p.get("type")?;
            p.get("data")?.as_str()
        };
        let Some(address) = text("Address").and_then(|a| BluetoothAddress::parse(a).ok()) else {
            continue;
        };
        // The path and the Address property must agree.
        if adapter.device_path(&address) != *path {
            continue;
        }
        let Some(name) = text("Name").or_else(|| text("Alias")) else {
            continue;
        };
        if !name.starts_with(name_prefix) {
            continue;
        }
        let connected = props
            .get("Connected")
            .and_then(|p| p.get("data"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let advertises_bulk_service = props
            .get("UUIDs")
            .and_then(|p| p.get("data"))
            .and_then(Value::as_array)
            .is_some_and(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|u| crate::Uuid128::parse(u).ok())
                    .any(|u| u == SERVICE_BULK)
            });
        found.push(KnownDevice {
            address,
            name: WorldText::new(name, NAME_MAX_BYTES),
            connected,
            advertises_bulk_service,
        });
        if found.len() >= MAX_LISTED_DEVICES {
            break;
        }
    }
    Ok(found)
}

/// [`list_known_devices`] with the Pinecil name prefix.
pub fn list_known_pinecils<R: CommandRunner>(
    runner: &mut R,
    adapter: &AdapterName,
    timeout: Duration,
) -> Result<Vec<KnownDevice>, InstrumentError> {
    list_known_devices(runner, adapter, PINECIL_NAME_PREFIX, timeout)
}
