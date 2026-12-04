//! Read-only inventory of the USB devices the kernel has enumerated, from
//! `bus/usb/devices/*` under the sysfs root.
//!
//! Each entry in that directory is a device (`1-1.4`, `usb1` for a root hub)
//! or an interface (`1-1.4:1.0`). Devices are read; interfaces are only
//! searched for the serial device nodes the kernel created (`ttyUSB0`,
//! `ttyACM0`).
//!
//! Attribute names (`idVendor`, `idProduct`, `manufacturer`, `product`,
//! `serial`, `speed`, `bDeviceClass`) are the standard `usb_device` ones;
//! `speed` is documented as Mbit/s, one of 1.5, 12, 480, 5000
//! (<https://github.com/torvalds/linux/blob/master/Documentation/ABI/stable/sysfs-bus-usb>).
//! `10000` and `20000` are read as the USB 3.1 and 3.2 rates; that spelling
//! is **to verify** on a real USB 3.1 link, and the bench has none (the CM4
//! carrier is USB 2.0).
//!
//! Device strings come from the device, so they are [`WorldText`]. Nothing
//! read from a device is ever part of an error message, and none of it goes
//! into an observation's provenance: other readers name their serial port
//! with [`SerialNode::endpoint_name`] (`/dev/ttyUSB0`), never a by-id path.
//!
//! The device-name syntax (`<bus>-<port>(.<port>)*`, `usb<bus>` for a root
//! hub) is the one the USB core uses; the parent of `1-1.4` is `1-1`, and
//! the parent of `1-1` is the root hub `usb1`.

use std::fs;
use std::path::Path;

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::{InstrumentError, RAW_TEXT_MAX_BYTES};
use sawbones_reading::WorldText;
use serde::{Deserialize, Serialize};

use crate::attr::Attr;

/// Most hubs in a chain: five hubs plus the device (USB 2.0 tier limit).
const MAX_PORT_DEPTH: usize = 7;

/// Where a device sits: the bus and the port numbers from the root hub
/// down. An empty path is the root hub itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UsbPort {
    /// The bus number.
    pub bus: u16,
    /// Port numbers, root first.
    pub path: Vec<u8>,
}

impl UsbPort {
    /// The port of the hub this device is plugged into, or `None` for a root
    /// hub. A device on a root-hub port has the root hub as its parent.
    pub fn parent(&self) -> Option<UsbPort> {
        if self.path.is_empty() {
            return None;
        }
        Some(UsbPort {
            bus: self.bus,
            path: self.path[..self.path.len() - 1].to_vec(),
        })
    }

    /// Whether this is a root hub.
    pub fn is_root_hub(&self) -> bool {
        self.path.is_empty()
    }

    /// The kernel's name for the device: `1-1.4`, or `usb1` for a root hub.
    pub fn kernel_name(&self) -> String {
        if self.path.is_empty() {
            return format!("usb{}", self.bus);
        }
        let ports: Vec<String> = self.path.iter().map(u8::to_string).collect();
        format!("{}-{}", self.bus, ports.join("."))
    }
}

/// Parses a device directory name into a [`UsbPort`]. `None` for an
/// interface name (`1-1.4:1.0`), a hub-port name, or anything else.
pub fn parse_port_name(name: &str) -> Option<UsbPort> {
    if let Some(bus) = name.strip_prefix("usb") {
        return Some(UsbPort {
            bus: plain_u16(bus)?,
            path: Vec::new(),
        });
    }
    let (bus, ports) = name.split_once('-')?;
    let bus = plain_u16(bus)?;
    let mut path = Vec::new();
    for part in ports.split('.') {
        let port: u8 = plain_u16(part)?.try_into().ok()?;
        if port == 0 {
            return None;
        }
        path.push(port);
    }
    if path.is_empty() || path.len() > MAX_PORT_DEPTH {
        return None;
    }
    Some(UsbPort { bus, path })
}

fn plain_u16(s: &str) -> Option<u16> {
    if s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// The negotiated link speed, from the `speed` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UsbSpeed {
    /// 1.5 Mbit/s.
    Low,
    /// 12 Mbit/s.
    Full,
    /// 480 Mbit/s (USB 2.0 high speed).
    High,
    /// 5000 Mbit/s (USB 3.0 SuperSpeed).
    Super,
    /// 10000 Mbit/s (USB 3.1 SuperSpeed+). Spelling to verify.
    SuperPlus10G,
    /// 20000 Mbit/s (USB 3.2). Spelling to verify.
    SuperPlus20G,
    /// Missing, `unknown` or not one of the above.
    Unknown,
}

impl UsbSpeed {
    /// Parses the text of a `speed` attribute.
    pub fn parse(text: &str) -> Self {
        match text.trim() {
            "1.5" => UsbSpeed::Low,
            "12" => UsbSpeed::Full,
            "480" => UsbSpeed::High,
            "5000" => UsbSpeed::Super,
            "10000" => UsbSpeed::SuperPlus10G,
            "20000" => UsbSpeed::SuperPlus20G,
            _ => UsbSpeed::Unknown,
        }
    }

    /// Megabits per second as exact text, `None` for [`UsbSpeed::Unknown`].
    pub const fn mbit_text(self) -> Option<&'static str> {
        match self {
            UsbSpeed::Low => Some("1.5"),
            UsbSpeed::Full => Some("12"),
            UsbSpeed::High => Some("480"),
            UsbSpeed::Super => Some("5000"),
            UsbSpeed::SuperPlus10G => Some("10000"),
            UsbSpeed::SuperPlus20G => Some("20000"),
            UsbSpeed::Unknown => None,
        }
    }

    /// Whether the link negotiated a USB 3 speed (5 Gbit/s or more).
    /// `false` for [`UsbSpeed::Unknown`]: an unknown link is not shown to be
    /// USB 3.
    pub const fn is_usb3(self) -> bool {
        matches!(
            self,
            UsbSpeed::Super | UsbSpeed::SuperPlus10G | UsbSpeed::SuperPlus20G
        )
    }
}

/// A serial device node the kernel created for a USB interface.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SerialNode {
    /// `ttyUSB` (usb-serial bridges: CH340, FTDI, CP210x) or `ttyACM` (CDC
    /// ACM: native-USB ESP32 boards).
    pub kind: SerialKind,
    /// The number after the prefix: `0` in `ttyUSB0`.
    pub index: u16,
}

impl SerialNode {
    /// The node's name under `/dev`.
    pub fn name(&self) -> String {
        format!("{}{}", self.kind.prefix(), self.index)
    }

    /// The endpoint name to put in another reader's provenance: the resolved
    /// kernel node, `/dev/ttyUSB0`. Never a `/dev/serial/by-id` link, which
    /// embeds the device's USB descriptor strings (manufacturer, product,
    /// serial number). The number is the kernel's and can change when
    /// devices are replugged in a different order, so a host that needs the
    /// same name every boot gives each device a udev symlink and uses that.
    pub fn endpoint_name(&self) -> String {
        format!("/dev/{}", self.name())
    }
}

/// Which kernel serial driver family made a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SerialKind {
    /// `ttyUSB`, from the usb-serial core.
    TtyUsb,
    /// `ttyACM`, from the CDC ACM driver.
    TtyAcm,
}

impl SerialKind {
    const fn prefix(self) -> &'static str {
        match self {
            SerialKind::TtyUsb => "ttyUSB",
            SerialKind::TtyAcm => "ttyACM",
        }
    }
}

fn parse_serial_name(name: &str) -> Option<SerialNode> {
    for kind in [SerialKind::TtyUsb, SerialKind::TtyAcm] {
        if let Some(rest) = name.strip_prefix(kind.prefix()) {
            return Some(SerialNode {
                kind,
                index: plain_u16(rest)?,
            });
        }
    }
    None
}

/// USB base class code for a hub (<https://www.usb.org/defined-class-codes>).
pub const CLASS_HUB: u8 = 0x09;

/// One enumerated USB device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbDevice {
    /// Where it is plugged in.
    pub port: UsbPort,
    /// The hub it is plugged into; `None` for a root hub.
    pub parent: Option<UsbPort>,
    /// `idVendor`.
    pub vendor_id: u16,
    /// `idProduct`.
    pub product_id: u16,
    /// `bDeviceClass`, if the attribute reads.
    pub device_class: Option<u8>,
    /// The negotiated link speed.
    pub speed: UsbSpeed,
    /// `devnum`, the address the kernel gave the device when it was
    /// enumerated. It changes when the device is unplugged and plugged in
    /// again on the same port (#380); `None` if the attribute does not read.
    pub devnum: Option<u32>,
    /// `manufacturer`, as the device reported it.
    pub manufacturer: Option<WorldText>,
    /// `product`, as the device reported it.
    pub product: Option<WorldText>,
    /// `serial`, as the device reported it.
    pub serial: Option<WorldText>,
    /// Serial device nodes the kernel made for this device's interfaces.
    pub serial_nodes: Vec<SerialNode>,
}

impl UsbDevice {
    /// Whether the device says it is a hub (`bDeviceClass` 09).
    pub fn is_hub(&self) -> bool {
        self.device_class == Some(CLASS_HUB)
    }

    /// The endpoint name of this device's serial node, if it has exactly
    /// one: see [`SerialNode::endpoint_name`]. `None` for none or several,
    /// because a guess between two nodes would put the wrong device's name
    /// on a reader.
    pub fn serial_endpoint(&self) -> Option<String> {
        match self.serial_nodes.as_slice() {
            [node] => Some(node.endpoint_name()),
            _ => None,
        }
    }

    /// What this device could be. See [`classify`]; a hub class is added as
    /// a verified [`UsbRole::Hub`] candidate.
    pub fn classification(&self) -> Classification {
        let mut c = classify(self.vendor_id, self.product_id);
        if self.is_hub() {
            c.candidates.insert(
                0,
                Candidate {
                    role: UsbRole::Hub,
                    ids: Verification::Verified,
                    source: "https://www.usb.org/defined-class-codes (base class 09h)",
                },
            );
        }
        c
    }
}

/// The result of scanning `bus/usb/devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbInventory {
    /// Devices, ordered by bus then port path (a hub before what is on it).
    pub devices: Vec<UsbDevice>,
    /// Entries that looked like devices but could not be read as one (no or
    /// malformed `idVendor` or `idProduct`, or a name that does not parse).
    pub skipped: usize,
}

impl UsbInventory {
    /// The device at `port`, if any.
    pub fn at(&self, port: &UsbPort) -> Option<&UsbDevice> {
        self.devices.iter().find(|d| &d.port == port)
    }

    /// Devices with this vendor and product id.
    pub fn with_id(&self, vendor_id: u16, product_id: u16) -> Vec<&UsbDevice> {
        self.devices
            .iter()
            .filter(|d| d.vendor_id == vendor_id && d.product_id == product_id)
            .collect()
    }

    /// The serial endpoint name of the device at `port`: see
    /// [`UsbDevice::serial_endpoint`].
    pub fn serial_endpoint_at(&self, port: &UsbPort) -> Option<String> {
        self.at(port).and_then(UsbDevice::serial_endpoint)
    }

    /// Devices directly below `hub`.
    pub fn children_of(&self, hub: &UsbPort) -> Vec<&UsbDevice> {
        self.devices
            .iter()
            .filter(|d| d.parent.as_ref() == Some(hub))
            .collect()
    }
}

/// Reads the inventory under `sys_root` (`/sys` in production).
///
/// [`InstrumentError::Absent`] if `bus/usb/devices` does not exist.
pub fn read_inventory(sys_root: &Path) -> Result<UsbInventory, InstrumentError> {
    let dir = sys_root.join("bus").join("usb").join("devices");
    let entries = fs::read_dir(&dir).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            InstrumentError::Absent(dir.display().to_string())
        } else {
            InstrumentError::Io(format!("{}: {}", dir.display(), e.kind()))
        }
    })?;
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();

    let mut devices = Vec::new();
    let mut skipped = 0usize;
    for name in &names {
        // Interfaces (`1-1.4:1.0`) are searched for serial nodes below, not
        // read as devices. Hub ports (`1-0:1.0`, `1-1.4-port2`) likewise.
        if name.contains(':') || name.contains("-port") {
            continue;
        }
        let Some(port) = parse_port_name(name) else {
            skipped += 1;
            continue;
        };
        match read_device(&dir, name, &names, port) {
            Some(device) => devices.push(device),
            None => skipped += 1,
        }
    }
    devices.sort_by(|a, b| a.port.cmp(&b.port));
    Ok(UsbInventory { devices, skipped })
}

fn read_device(dir: &Path, name: &str, names: &[String], port: UsbPort) -> Option<UsbDevice> {
    let dev = SysfsDir::new(dir.join(name));
    let vendor_id = hex_id(&dev, "idVendor", 4)?;
    let product_id = hex_id(&dev, "idProduct", 4)?;
    let device_class = hex_id(&dev, "bDeviceClass", 2).and_then(|c| u8::try_from(c).ok());
    let speed = Attr::read(&dev, "speed")
        .ok()
        .and_then(|a| a.text().ok().map(UsbSpeed::parse))
        .unwrap_or(UsbSpeed::Unknown);
    let devnum = Attr::read(&dev, "devnum")
        .ok()
        .and_then(|a| a.text().ok().and_then(|t| t.trim().parse::<u32>().ok()));
    let string = |attr: &str| {
        dev.read_bytes(attr).ok().map(|bytes| {
            let end = bytes
                .iter()
                .rposition(|b| !b.is_ascii_whitespace())
                .map_or(0, |i| i + 1);
            WorldText::from_bytes_lossy(&bytes[..end], RAW_TEXT_MAX_BYTES)
        })
    };

    let prefix = format!("{name}:");
    let mut serial_nodes = Vec::new();
    for iface in names.iter().filter(|n| n.starts_with(&prefix)) {
        collect_serial_nodes(&dir.join(iface), &mut serial_nodes);
    }
    serial_nodes.sort();
    serial_nodes.dedup();

    Some(UsbDevice {
        parent: port.parent(),
        port,
        vendor_id,
        product_id,
        device_class,
        speed,
        devnum,
        manufacturer: string("manufacturer"),
        product: string("product"),
        serial: string("serial"),
        serial_nodes,
    })
}

/// Finds `ttyUSBn` / `ttyACMn` below one interface directory. Two layouts
/// exist: usb-serial puts a `ttyUSBn` device directly under the interface
/// (with the tty class device below it), and CDC ACM puts the tty class
/// device under `tty/` (kernel `usb-serial.c` sets `port->dev.parent` to the
/// interface; `cdc-acm.c` registers the tty on the interface). Both layouts
/// are searched; exact placement on Raspberry Pi OS is **to verify**.
fn collect_serial_nodes(iface: &Path, out: &mut Vec<SerialNode>) {
    let mut scan = |dir: &Path| {
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.filter_map(Result::ok) {
                if let Some(node) = e.file_name().to_str().and_then(parse_serial_name) {
                    out.push(node);
                }
            }
        }
    };
    scan(iface);
    scan(&iface.join("tty"));
    if let Ok(entries) = fs::read_dir(iface) {
        for e in entries.filter_map(Result::ok) {
            if e.file_name().to_str().and_then(parse_serial_name).is_some() {
                scan(&e.path().join("tty"));
            }
        }
    }
}

/// A fixed-width hex attribute (`idVendor` is four digits, `bDeviceClass`
/// two). Anything else is `None`.
fn hex_id(dev: &SysfsDir, attr: &str, width: usize) -> Option<u16> {
    let a = Attr::read(dev, attr).ok()?;
    let text = a.text().ok()?;
    if text.len() != width || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(text, 16).ok()
}

/// What a device could be on this bench.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UsbRole {
    /// A USB hub (by class code, not by id).
    Hub,
    /// The OWON XDM1241's data port (a CH340 serial bridge).
    MeterDataPort,
    /// An ESP32-family development board behind a USB-to-serial bridge.
    Esp32Board,
    /// An ESP32-family chip with native USB (Espressif vendor id).
    Esp32NativeUsb,
    /// The POWER-Z KM003C USB power meter (served by the `powerz` driver).
    PowerMeterKm003c,
    /// The Waveshare isolated USB to RS232/RS485/TTL adapter (FT232R).
    IsolatedSerialAdapter,
    /// The ALFA AWUS036AC Wi-Fi adapter (RTL8812AU).
    WifiAdapterRtl8812au,
}

/// Whether a primary source ties this VID:PID to this role. `Verified`
/// means the cited source names the product or vendor for this role.
/// `ToVerify` means only part of the link is sourced (for example the id is
/// in a kernel driver table but the bench product that uses it is from the
/// owner's parts list). Which physical device on the bench has an id is only
/// known on arrival day either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verification {
    /// The cited primary source ties the id to this role.
    Verified,
    /// The link is partly sourced or an untested bench assumption. Confirm
    /// with a real device.
    ToVerify,
}

/// One possible role for a VID:PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Candidate {
    /// The role.
    pub role: UsbRole,
    /// Whether `source` ties the id to this role.
    pub ids: Verification,
    /// Where the id comes from.
    pub source: &'static str,
}

/// The candidates for a VID:PID. Never a verdict: an id can belong to many
/// products, and the bench has at least one id (CH340) shared by two roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Classification {
    /// The vendor id looked up.
    pub vendor_id: u16,
    /// The product id looked up.
    pub product_id: u16,
    /// Every role the bench could give this id, in table order. Empty for
    /// an unknown device.
    pub candidates: Vec<Candidate>,
}

impl Classification {
    /// Whether the id fits more than one role.
    pub fn is_ambiguous(&self) -> bool {
        self.candidates.len() > 1
    }

    /// Whether the id is not in the table at all.
    pub fn is_unknown(&self) -> bool {
        self.candidates.is_empty()
    }

    /// The role, only when the table has exactly one for this id. Even then
    /// it is a candidate for the host to confirm, not a fact.
    pub fn sole_candidate(&self) -> Option<&Candidate> {
        match self.candidates.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }
}

struct Row {
    vendor_id: u16,
    /// `None` matches every product id of the vendor.
    product_id: Option<u16>,
    role: UsbRole,
    ids: Verification,
    source: &'static str,
}

const TABLE: &[Row] = &[
    Row {
        vendor_id: 0x1a86,
        product_id: Some(0x7523),
        role: UsbRole::MeterDataPort,
        // The id is in the kernel `ch341` driver. That the XDM1241's data
        // port uses a CH340 is from the owner's brief, not yet seen on the
        // device.
        ids: Verification::ToVerify,
        source: "kernel drivers/usb/serial/ch341.c lists 1a86:7523; meter use is to verify",
    },
    Row {
        vendor_id: 0x1a86,
        product_id: Some(0x7523),
        role: UsbRole::Esp32Board,
        ids: Verification::ToVerify,
        source: "kernel drivers/usb/serial/ch341.c lists 1a86:7523; that many ESP32 dev boards use a CH340 is common knowledge, not sourced here",
    },
    Row {
        vendor_id: 0x5fc9,
        product_id: Some(0x0063),
        role: UsbRole::PowerMeterKm003c,
        ids: Verification::Verified,
        source: "kernel drivers/hwmon/powerz.c: ChargerLAB POWER-Z KM003C",
    },
    Row {
        vendor_id: 0x0403,
        product_id: Some(0x6001),
        role: UsbRole::IsolatedSerialAdapter,
        ids: Verification::ToVerify,
        source: "kernel drivers/usb/serial/ftdi_sio_ids.h: FTDI_VID 0403, FTDI_8U232AM_PID 6001; that the Waveshare adapter reports it is from the parts list, not yet seen",
    },
    Row {
        vendor_id: 0x10c4,
        product_id: Some(0xea60),
        role: UsbRole::Esp32Board,
        ids: Verification::ToVerify,
        source: "kernel drivers/usb/serial/cp210x.c: 10c4:ea60 (CP210x factory default); that ESP32 boards use it is common knowledge, not sourced here",
    },
    Row {
        vendor_id: 0x303a,
        product_id: None,
        role: UsbRole::Esp32NativeUsb,
        ids: Verification::Verified,
        source: "https://docs.espressif.com/projects/arduino-esp32/en/latest/api/usb.html (default VID 0x303A); product ids vary",
    },
    Row {
        vendor_id: 0x0bda,
        product_id: Some(0x8812),
        role: UsbRole::WifiAdapterRtl8812au,
        ids: Verification::ToVerify,
        source: "kernel drivers/net/wireless/realtek/rtw88/rtw8812au.c: 0bda:8812 (RTL8812AU); that the ALFA AWUS036AC reports it is from the parts list, not yet seen",
    },
];

/// Looks a VID:PID up in the bench's table. See [`Classification`]: this
/// returns candidates, not a verdict. `1a86:7523` returns both the meter's
/// data port and an ESP32 board, because the id cannot tell them apart; a
/// later step (the meter answering `*IDN?`) has to.
pub fn classify(vendor_id: u16, product_id: u16) -> Classification {
    let candidates = TABLE
        .iter()
        .filter(|r| r.vendor_id == vendor_id && r.product_id.is_none_or(|p| p == product_id))
        .map(|r| Candidate {
            role: r.role,
            ids: r.ids,
            source: r.source,
        })
        .collect();
    Classification {
        vendor_id,
        product_id,
        candidates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(bus: u16, path: &[u8]) -> UsbPort {
        UsbPort {
            bus,
            path: path.to_vec(),
        }
    }

    #[test]
    fn device_names_parse_and_round_trip() {
        assert_eq!(parse_port_name("usb1"), Some(port(1, &[])));
        assert_eq!(parse_port_name("1-1"), Some(port(1, &[1])));
        assert_eq!(parse_port_name("2-1.4.2"), Some(port(2, &[1, 4, 2])));
        for n in ["usb1", "1-1", "2-1.4.2", "1-1.2.3.4.5.6.7"] {
            assert_eq!(parse_port_name(n).unwrap().kernel_name(), n);
        }
    }

    #[test]
    fn names_that_are_not_devices_do_not_parse() {
        for bad in [
            "",
            "usb",
            "usbx",
            "1-",
            "-1",
            "1-0",
            "1-1.",
            "1-1..2",
            "1-1.0",
            "1-256",
            "1-1:1.0",
            "1-1.4:1.0",
            "1-0:1.0",
            "1-1.2.3.4.5.6.7.8",
            "a-1",
            "1_1",
            "+1-1",
            "1-1.4-port2",
            "usb1:x",
            "1-1 ",
            "70000-1",
        ] {
            assert_eq!(parse_port_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn parents_walk_up_to_the_root_hub() {
        assert_eq!(port(1, &[1, 4]).parent(), Some(port(1, &[1])));
        assert_eq!(port(1, &[1]).parent(), Some(port(1, &[])));
        assert_eq!(port(1, &[]).parent(), None);
        assert!(port(3, &[]).is_root_hub());
        assert!(!port(3, &[2]).is_root_hub());
    }

    #[test]
    fn speed_parses_and_only_5000_and_up_is_usb3() {
        for (text, speed, usb3) in [
            ("1.5", UsbSpeed::Low, false),
            ("12", UsbSpeed::Full, false),
            ("480\n", UsbSpeed::High, false),
            ("5000", UsbSpeed::Super, true),
            ("10000", UsbSpeed::SuperPlus10G, true),
            ("20000", UsbSpeed::SuperPlus20G, true),
            ("unknown", UsbSpeed::Unknown, false),
            ("", UsbSpeed::Unknown, false),
            ("4800", UsbSpeed::Unknown, false),
            ("480 ", UsbSpeed::High, false),
        ] {
            assert_eq!(UsbSpeed::parse(text), speed, "{text:?}");
            assert_eq!(speed.is_usb3(), usb3, "{text:?}");
        }
        assert_eq!(UsbSpeed::High.mbit_text(), Some("480"));
        assert_eq!(UsbSpeed::Unknown.mbit_text(), None);
    }

    #[test]
    fn serial_node_names_parse_strictly() {
        assert_eq!(
            parse_serial_name("ttyUSB0"),
            Some(SerialNode {
                kind: SerialKind::TtyUsb,
                index: 0
            })
        );
        assert_eq!(parse_serial_name("ttyACM12").unwrap().name(), "ttyACM12");
        for bad in [
            "ttyUSB", "ttyUSBx", "tty0", "ttyS0", "ttyUSB-1", "ttyUSB0 ", "xttyUSB0",
        ] {
            assert_eq!(parse_serial_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn ch340_is_ambiguous_and_never_a_verdict() {
        let c = classify(0x1a86, 0x7523);
        assert!(c.is_ambiguous());
        assert_eq!(c.sole_candidate(), None);
        let roles: Vec<_> = c.candidates.iter().map(|x| x.role).collect();
        assert_eq!(roles, [UsbRole::MeterDataPort, UsbRole::Esp32Board]);
        // The meter role depends on an unconfirmed bench assumption.
        assert_eq!(c.candidates[0].ids, Verification::ToVerify);
    }

    #[test]
    fn the_other_bench_ids_classify() {
        let sole = |v, p| classify(v, p).sole_candidate().copied().unwrap();
        assert_eq!(sole(0x5fc9, 0x0063).role, UsbRole::PowerMeterKm003c);
        assert_eq!(sole(0x0403, 0x6001).role, UsbRole::IsolatedSerialAdapter);
        assert_eq!(sole(0x10c4, 0xea60).role, UsbRole::Esp32Board);
        assert_eq!(sole(0x0bda, 0x8812).role, UsbRole::WifiAdapterRtl8812au);
        // Any Espressif product id.
        assert_eq!(sole(0x303a, 0x1001).role, UsbRole::Esp32NativeUsb);
        assert_eq!(sole(0x303a, 0x0002).role, UsbRole::Esp32NativeUsb);
        assert_eq!(sole(0x303a, 0xffff).role, UsbRole::Esp32NativeUsb);
    }

    #[test]
    fn only_ids_a_source_ties_to_the_role_are_marked_verified() {
        let verified = |v, p| classify(v, p).candidates[0].ids == Verification::Verified;
        assert!(verified(0x5fc9, 0x0063));
        assert!(verified(0x303a, 0x1001));
        assert!(!verified(0x0403, 0x6001));
        assert!(!verified(0x10c4, 0xea60));
        assert!(!verified(0x0bda, 0x8812));
        assert!(!verified(0x1a86, 0x7523));
    }

    #[test]
    fn near_misses_are_unknown() {
        for (v, p) in [
            (0x1a86, 0x7522),
            (0x7523, 0x1a86),
            (0x5fc9, 0x0061),
            (0x0403, 0x6010),
            (0x10c4, 0xea61),
            (0x303b, 0x1001),
            (0x0bda, 0x8813),
            (0x0000, 0x0000),
        ] {
            assert!(classify(v, p).is_unknown(), "{v:04x}:{p:04x}");
        }
    }

    #[test]
    fn every_row_cites_a_source() {
        for r in TABLE {
            assert!(!r.source.is_empty());
        }
    }
}
