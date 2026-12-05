//! The simulated bench behind `saw-bench --sim`: the real readers and the
//! real host, against a simulated meter ([`SimMeter`]), a simulated radar
//! link, and fake `/sys` and `/proc` trees built in a temporary directory.
//! Nothing here touches a device. Every value, id and string in the trees
//! is synthetic.
//!
//! | Instrument | Reader | Backed by |
//! | --- | --- | --- |
//! | `meter` | `Xdm1241` | [`SimMeter`] on DC volts, reading 5.0123 V |
//! | `usbpower` | `Km003c` | a `powerz` hwmon directory, VBUS 5.012 V, IBUS 0.250 A |
//! | `climate` | `Sht45` | an `sht4x` hwmon directory, 25.100 °C |
//! | `probe` | `Ds18b20` | a 1-Wire directory, 25.300 °C |
//! | `dht` | `Dht22` | an IIO directory, 31.000 °C (disagrees with `climate` on purpose) |
//! | `radar` | `Ld2410` | a link that repeats the vendor document's example frame |
//! | `accel` | `KionixAccel` | an IIO `kxcjk1013` directory at rest (z about 1 g) |
//! | `solar_tap` | `HostTap` | a listen-only link replaying synthetic Modbus RTU frames, one with a bad checksum |
//! | `lan` | `NetCheck` | a fake `/sys/class/net/eth0` and a runner that answers `ethtool -S` only |
//! | `brain` | `BrainHealth` | a thermal zone, a kernel release and a board model |
//! | `iron` | `Pinecil` | [`SimIron`]: a scripted Bluetooth source that makes one joint every ten polls |
//!
//! Pairs: `vbus` (meter against power meter: agree), `bench_temp` (SHT45
//! against DS18B20: agree) and `dht_temp` (SHT45 against DHT22: disagree).
//! The USB inventory is a hub with a CH340, the power meter and an FT232R
//! adapter on it. The export outbox is written under `state/` in the tree.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "in-process-meter")]
use sawbones_instrument::Link;
use sawbones_instrument::{Clock, InstrumentError, ListenLink, ManualClock};
use sawbones_pinecil::{
    GattSource, Uuid128, CHAR_BUILD, CHAR_BULK_LIVE_DATA, CHAR_DEVICE_ID, CHAR_DEVICE_SERIAL,
};
use sawbones_reading::UtcNanos;
#[cfg(feature = "in-process-meter")]
use sawbones_xdm1241::{SimControl, SimMeter};

use crate::config::{self, Config, InstrumentConfig, Kind};
use crate::host::{Host, Opener};
use crate::readers;
use crate::sim_links::{SimNetRunner, SimSolarLink};

/// When simulated time starts: 2026-12-08T00:00:00Z.
pub const SIM_START: UtcNanos = UtcNanos::from_unix_nanos(1_796_688_000_000_000_000);

/// The LD2410C vendor document's basic report example (v1.00): a
/// stationary target, moving distance 81 cm, stationary energy 59.
pub const SIM_RADAR_FRAME: [u8; 23] = [
    0xF4, 0xF3, 0xF2, 0xF1, 0x0D, 0x00, 0x02, 0xAA, 0x02, 0x51, 0x00, 0x00, 0x00, 0x00, 0x3B, 0x00,
    0x00, 0x55, 0x00, 0xF8, 0xF7, 0xF6, 0xF5,
];

/// The meter's link: a [`SimMeter`], or a hang-up while unplugged.
#[cfg(feature = "in-process-meter")]
#[derive(Debug, Clone)]
pub struct SharedMeter {
    meter: SimMeter,
    unplugged: Arc<AtomicBool>,
}

#[cfg(feature = "in-process-meter")]
fn hang_up() -> io::Error {
    io::Error::from(sawbones_serial::HANG_UP_KIND)
}

#[cfg(feature = "in-process-meter")]
impl ListenLink for SharedMeter {
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if self.unplugged.load(Ordering::SeqCst) {
            return Err(hang_up());
        }
        self.meter.read(buf, timeout)
    }
}

#[cfg(feature = "in-process-meter")]
impl Link for SharedMeter {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.unplugged.load(Ordering::SeqCst) {
            return Err(hang_up());
        }
        self.meter.write_all(bytes)
    }
}

/// A receive-only link that delivers one frame per read.
#[derive(Debug, Clone)]
pub struct RepeatingFrames {
    frame: Vec<u8>,
}

impl RepeatingFrames {
    /// A link that repeats `frame`.
    #[must_use]
    pub fn new(frame: &[u8]) -> Self {
        RepeatingFrames {
            frame: frame.to_vec(),
        }
    }
}

impl ListenLink for RepeatingFrames {
    fn read(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        let n = self.frame.len().min(buf.len());
        buf[..n].copy_from_slice(&self.frame[..n]);
        Ok(n)
    }
}

/// One step of the simulated iron's cycle: tip and setpoint in degrees C,
/// estimated power in tenths of a watt.
const IRON_CYCLE: [(u32, u32, u32); 10] = [
    (350, 350, 50),
    (350, 350, 50),
    (350, 350, 50),
    (350, 350, 50),
    (348, 350, 250),
    (330, 350, 300),
    (335, 350, 280),
    (342, 350, 200),
    (347, 350, 120),
    (350, 350, 60),
];

/// A simulated Pinecil V2 over Bluetooth: synthetic build, serial and
/// factory id, and a bulk payload that steps through a ten-step cycle, one
/// joint (a power surge with a tip dip and a recovery) every ten reads.
#[derive(Debug, Clone)]
pub struct SimIron {
    step: Arc<AtomicU64>,
}

impl SimIron {
    /// The bulk payload for cycle step `n`.
    #[must_use]
    pub fn bulk(n: u64) -> Vec<u8> {
        let (tip, setpoint, watts) = IRON_CYCLE[usize::try_from(n % 10).unwrap_or(0)];
        let uptime = u32::try_from(n.saturating_mul(10)).unwrap_or(u32::MAX);
        let words = [
            tip, setpoint, 201, 250, 128, 3, 62, uptime, uptime, 400, 10_000, 5, 1, watts,
        ];
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}

impl GattSource for SimIron {
    fn read(&mut self, characteristic: Uuid128) -> Result<Vec<u8>, InstrumentError> {
        Ok(if characteristic == CHAR_BUILD {
            b"v2.22-synthetic".to_vec()
        } else if characteristic == CHAR_DEVICE_SERIAL {
            vec![0, 0, 0, 0, 0, 0, 0, 1]
        } else if characteristic == CHAR_DEVICE_ID {
            vec![0, 0, 0, 1]
        } else if characteristic == CHAR_BULK_LIVE_DATA {
            Self::bulk(self.step.fetch_add(1, Ordering::SeqCst))
        } else {
            return Err(InstrumentError::Unsupported("not simulated"));
        })
    }
}

/// The simulated world: the temporary tree, the meter and the clock. The
/// tree is removed when the world is dropped.
#[derive(Debug)]
pub struct SimWorld {
    root: PathBuf,
    #[cfg(feature = "in-process-meter")]
    meter: SimMeter,
    unplugged: Arc<AtomicBool>,
    iron_step: Arc<AtomicU64>,
    clock: ManualClock,
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

fn write_under(root: &Path, rel: &str, text: &str) -> io::Result<()> {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}

fn device(root: &Path, name: &str, ids: [&str; 4], strings: [&str; 3]) -> io::Result<()> {
    let dir = format!("sys/devices/usbtree/{name}");
    for (attr, value) in ["idVendor", "idProduct", "bDeviceClass", "speed"]
        .into_iter()
        .zip(ids)
    {
        write_under(root, &format!("{dir}/{attr}"), &format!("{value}\n"))?;
    }
    for (attr, value) in ["manufacturer", "product", "serial"]
        .into_iter()
        .zip(strings)
    {
        if !value.is_empty() {
            write_under(root, &format!("{dir}/{attr}"), &format!("{value}\n"))?;
        }
    }
    link(root, &format!("sys/bus/usb/devices/{name}"), &dir)
}

fn link(root: &Path, link: &str, target: &str) -> io::Result<()> {
    let link = root.join(link);
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)?;
    }
    std::os::unix::fs::symlink(root.join(target), link)
}

/// Writes the fake `/sys` and `/proc` trees of the simulated bench under
/// `root` (the power meter, the climate sensors, the brain and the USB
/// tree). Every value is synthetic. [`SimWorld`] and the OS-level fake
/// bench in `sawbones-bench-fakes` both build their trees with this one
/// function.
///
/// # Errors
///
/// An I/O error writing the tree.
pub fn build_tree(root: &Path) -> io::Result<()> {
    // The power meter: the layout the upstream powerz driver registers.
    let pz = "sys/class/hwmon/hwmon3";
    write_under(root, &format!("{pz}/name"), "powerz\n")?;
    for (n, label, value) in [
        ("in0", "VBUS", "5012"),
        ("in1", "VCC1", "1650"),
        ("in2", "VCC2", "0"),
        ("in3", "VDP", "612"),
        ("in4", "VDM", "598"),
        ("in5", "VDD", "3300"),
    ] {
        write_under(root, &format!("{pz}/{n}_input"), &format!("{value}\n"))?;
        write_under(root, &format!("{pz}/{n}_label"), &format!("{label}\n"))?;
    }
    write_under(root, &format!("{pz}/curr1_input"), "250\n")?;
    write_under(root, &format!("{pz}/curr1_label"), "IBUS\n")?;
    write_under(root, &format!("{pz}/temp1_input"), "27500\n")?;
    write_under(root, &format!("{pz}/temp1_label"), "TEMP\n")?;
    // Climate sensors.
    write_under(root, "sys/class/hwmon/hwmon4/name", "sht4x\n")?;
    write_under(root, "sys/class/hwmon/hwmon4/temp1_input", "25100\n")?;
    write_under(root, "sys/class/hwmon/hwmon4/humidity1_input", "41000\n")?;
    let w1 = "sys/bus/w1/devices/28-00000000abcd";
    write_under(root, &format!("{w1}/name"), "28-00000000abcd\n")?;
    write_under(root, &format!("{w1}/temperature"), "25300\n")?;
    let iio = "sys/bus/iio/devices/iio:device0";
    write_under(root, &format!("{iio}/name"), "dht11\n")?;
    write_under(root, &format!("{iio}/in_temp_input"), "31000\n")?;
    write_under(root, &format!("{iio}/in_humidityrelative_input"), "40000\n")?;
    let acc = "sys/bus/iio/devices/iio:device1";
    write_under(root, &format!("{acc}/name"), "kxcjk1013\n")?;
    write_under(root, &format!("{acc}/in_accel_scale"), "0.038326\n")?;
    write_under(root, &format!("{acc}/in_accel_x_raw"), "0\n")?;
    write_under(root, &format!("{acc}/in_accel_y_raw"), "0\n")?;
    write_under(root, &format!("{acc}/in_accel_z_raw"), "256\n")?;
    // The network interface the passive checks read.
    write_under(root, "sys/class/net/eth0/carrier", "1\n")?;
    write_under(root, "sys/class/net/eth0/speed", "1000\n")?;
    // The brain.
    write_under(root, "sys/class/thermal/thermal_zone0/temp", "48312\n")?;
    write_under(root, "proc/sys/kernel/osrelease", "6.12.0-synthetic\n")?;
    write_under(root, "proc/device-tree/model", "Synthetic Compute Module\0")?;
    // USB: a hub with a CH340 (the meter's data port), the power meter
    // and an FT232R adapter.
    device(root, "usb1", ["1d6b", "0002", "09", "480"], ["", "", ""])?;
    device(
        root,
        "1-1",
        ["05e3", "0608", "09", "480"],
        ["", "USB2.0 Hub", ""],
    )?;
    device(
        root,
        "1-1.1",
        ["1a86", "7523", "ff", "12"],
        ["wch.cn", "USB Serial", ""],
    )?;
    device(
        root,
        "1-1.3",
        ["5fc9", "0063", "00", "12"],
        ["SyntheticLab", "Synthetic power meter", "SYNTH0001"],
    )?;
    device(
        root,
        "1-1.4",
        ["0403", "6001", "00", "12"],
        ["FTDI", "FT232R USB UART", "SYNTHFT01"],
    )?;
    fs::create_dir_all(root.join("sys/devices/usbtree/1-1.1/1-1.1:1.0/ttyUSB0/tty/ttyUSB0"))?;
    link(
        root,
        "sys/bus/usb/devices/1-1.1:1.0",
        "sys/devices/usbtree/1-1.1/1-1.1:1.0",
    )?;
    fs::create_dir_all(root.join("sys/devices/usbtree/1-1.4/1-1.4:1.0/ttyUSB1"))?;
    link(
        root,
        "sys/bus/usb/devices/1-1.4:1.0",
        "sys/devices/usbtree/1-1.4/1-1.4:1.0",
    )
}

impl SimWorld {
    /// Builds the trees in a fresh directory under the system's temporary
    /// directory.
    ///
    /// # Errors
    ///
    /// An I/O error writing the tree.
    pub fn new() -> io::Result<Self> {
        let root =
            std::env::temp_dir().join(format!("saw-bench-sim-{}-{}", std::process::id(), unique()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        #[cfg(feature = "in-process-meter")]
        let meter = SimMeter::new();
        #[cfg(feature = "in-process-meter")]
        meter.control().set_primary_reply(b"5.0123E+00");
        let world = SimWorld {
            root,
            #[cfg(feature = "in-process-meter")]
            meter,
            unplugged: Arc::new(AtomicBool::new(false)),
            iron_step: Arc::new(AtomicU64::new(0)),
            clock: ManualClock::new(SIM_START),
        };
        build_tree(&world.root)?;
        Ok(world)
    }

    /// Writes `text` to `rel` under the tree, making parent directories.
    ///
    /// # Errors
    ///
    /// An I/O error.
    pub fn write(&self, rel: &str, text: &str) -> io::Result<()> {
        write_under(&self.root, rel, text)
    }

    /// Removes `rel` (a file or a directory) from the tree.
    ///
    /// # Errors
    ///
    /// An I/O error.
    pub fn remove(&self, rel: &str) -> io::Result<()> {
        let path = self.root.join(rel);
        if path.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
    }

    /// The tree's root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The simulated clock. Clones share its time.
    #[must_use]
    pub fn clock(&self) -> ManualClock {
        self.clock.clone()
    }

    /// The simulated meter's control handle, for a test to turn its knobs.
    #[cfg(feature = "in-process-meter")]
    #[must_use]
    pub fn meter(&self) -> SimControl {
        self.meter.control()
    }

    /// Unplugs the simulated meter (its link hangs up and opening it fails
    /// as absent) or plugs it back in.
    pub fn set_meter_unplugged(&self, unplugged: bool) {
        self.unplugged.store(unplugged, Ordering::SeqCst);
    }

    /// The state directory for the export outbox, inside the tree.
    #[must_use]
    pub fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    /// The configuration file text of the simulated bench.
    #[must_use]
    pub fn config_text(&self) -> String {
        let r = self.root.display();
        format!(
            r#"# The simulated bench (saw-bench --sim). Every path is in a temporary tree.
[host]
poll_ms = 1000
history = 16
allow_stimulus = false
bench_max_volts = "12"
usb_sys_root = "{r}/sys"
heartbeat_s = 60

[[instrument]]
id = "meter"
kind = "xdm1241"
label = "sim-meter"
port = "/sim/meter"
mark_set = "2026-12-01"

[[instrument]]
id = "usbpower"
kind = "km003c"
discover = "{r}/sys/class/hwmon"

[[instrument]]
id = "climate"
kind = "sht45"
discover = "{r}/sys/class/hwmon"

[[instrument]]
id = "probe"
kind = "ds18b20"
sysfs = "{r}/sys/bus/w1/devices/28-00000000abcd"

[[instrument]]
id = "dht"
kind = "dht22"
sysfs = "{r}/sys/bus/iio/devices/iio:device0"

[[instrument]]
id = "radar"
kind = "ld2410"
label = "sim-radar"
port = "/sim/radar"
mark_set = "2026-12-01"

[[instrument]]
id = "accel"
kind = "accel"
sysfs = "{r}/sys/bus/iio/devices/iio:device1"

[[instrument]]
id = "solar_tap"
kind = "serial_tap"
label = "sim-solar"
port = "/sim/solar"
mark_set = "2026-12-01"
line = "9600-8N1"
max_seconds = 86400

[[instrument]]
id = "lan"
kind = "netcheck"
interface = "eth0"
net_root = "{r}/sys/class/net"

[[instrument]]
id = "brain"
kind = "brain"
sys_root = "{r}/sys"
proc_root = "{r}/proc"

[[instrument]]
id = "iron"
kind = "pinecil"
label = "sim-iron"
address = "00:00:00:00:00:01"

[[pair]]
name = "vbus"
a = "meter/primary"
b = "usbpower/vbus"
relative_ppm = 5000
absolute = "0.005"
max_skew_ms = 2000

[[pair]]
name = "bench_temp"
a = "climate/temp"
b = "probe/probe"
relative_ppm = 0
absolute = "0.5"
max_skew_ms = 2000

[[pair]]
name = "dht_temp"
a = "climate/temp"
b = "dht/temp"
relative_ppm = 0
absolute = "0.5"
max_skew_ms = 2000
"#
        )
    }

    /// The simulated bench's configuration, validated by the same parser
    /// as a real file.
    ///
    /// # Errors
    ///
    /// The parser's error, for an unusual temporary directory path.
    pub fn config(&self) -> Result<Config, config::ConfigError> {
        config::parse(&self.config_text())
    }

    /// The opener for one instrument of the simulated bench: the simulated
    /// meter and radar for the serial kinds, the real readers on the tree
    /// for everything else.
    #[must_use]
    pub fn opener(&self, config: &InstrumentConfig) -> Opener {
        let clock: Arc<dyn Clock> = Arc::new(self.clock.clone());
        match config.kind {
            #[cfg(not(feature = "in-process-meter"))]
            Kind::Xdm1241 => Box::new(|| {
                Err(InstrumentError::Unsupported(
                    "the simulated meter needs the in-process-meter feature",
                ))
            }),
            #[cfg(feature = "in-process-meter")]
            Kind::Xdm1241 => {
                let link = SharedMeter {
                    meter: self.meter.clone(),
                    unplugged: Arc::clone(&self.unplugged),
                };
                let config = config.clone();
                Box::new(move || {
                    if link.unplugged.load(Ordering::SeqCst) {
                        return Err(InstrumentError::Absent("simulated meter unplugged".into()));
                    }
                    let endpoint = format!("{}@115200-8N1", config.label);
                    readers::meter(&config, &endpoint, link.clone(), &clock)
                })
            }
            Kind::Ld2410 => {
                let config = config.clone();
                Box::new(move || {
                    let endpoint = format!("{}@256000-8N1", config.label);
                    readers::radar(
                        &config,
                        &endpoint,
                        RepeatingFrames::new(&SIM_RADAR_FRAME),
                        &clock,
                    )
                })
            }
            Kind::SerialTap => {
                let config = config.clone();
                let state = self.state_dir();
                let mut made = 0_u32;
                Box::new(move || {
                    fs::create_dir_all(&state)
                        .map_err(|_| InstrumentError::Io("state directory".into()))?;
                    let (file, _) = crate::taps::create_capture_file(&state, &config.id, made)?;
                    made += 1;
                    let endpoint = format!("{}@9600-8N1", config.label);
                    readers::serial_tap(&config, &endpoint, SimSolarLink::new(), file, &clock)
                })
            }
            Kind::Netcheck => {
                let config = config.clone();
                Box::new(move || match &config.endpoint {
                    config::Endpoint::Net {
                        interface,
                        net_root,
                    } => readers::netcheck(&config, interface, net_root, SimNetRunner, &clock),
                    _ => Err(InstrumentError::Unsupported("not a network endpoint")),
                })
            }
            Kind::Pinecil => {
                let config = config.clone();
                let step = Arc::clone(&self.iron_step);
                Box::new(move || {
                    readers::iron(
                        &config,
                        SimIron {
                            step: Arc::clone(&step),
                        },
                        &clock,
                    )
                })
            }
            _ => readers::real_opener(config, clock),
        }
    }

    /// A host on the simulated bench.
    ///
    /// # Errors
    ///
    /// The parser's error, for an unusual temporary directory path.
    pub fn host(&self) -> Result<Host, config::ConfigError> {
        let config = self.config()?;
        Ok(Host::new(config, Arc::new(self.clock.clone()), |c| {
            self.opener(c)
        }))
    }
}

impl Drop for SimWorld {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
