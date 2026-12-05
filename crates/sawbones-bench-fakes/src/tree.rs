//! The fake bench: serial fakes on pseudo-terminals, the fake `/sys` and
//! `/proc` trees, and a `bench.toml` for `saw-bench --config`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sawbones_instrument::{Link, ListenLink};
use sawbones_mvp_host::sim::{build_tree, SIM_RADAR_FRAME};
use sawbones_xdm1241::{Effect, SetFault, SimControl, SimMeter};

use crate::fault::{Device, Fault};
use crate::pty::{lock, Cmd, DeviceSide, SerialFake};

/// The one command lines the real meter reader may send. The tests assert
/// the fake meter received nothing else.
pub const ALLOWED_METER_QUERIES: [&[u8]; 8] = [
    b"*IDN?", b"FUNC?", b"FUNC2?", b"MEAS1?", b"MEAS2?", b"RANGE1?", b"AUTO1?", b"RATE?",
];

/// Every set line the real meter reader may send for an instrument-only
/// change: the function lines of the functions that apply no stimulus, auto
/// range, the range numbers and the rates. The tests of instrument-only
/// changes assert the fake meter received nothing outside this list and
/// [`ALLOWED_METER_QUERIES`], and (separately) no stimulus set line at all.
pub const ALLOWED_METER_SET_LINES: [&[u8]; 15] = [
    b"CONF:VOLT:DC",
    b"CONF:VOLT:AC",
    b"CONF:FREQ",
    b"CONF:PER",
    b"CONF:TEMP:RTD",
    b"AUTO",
    b"RANGE 1",
    b"RANGE 2",
    b"RANGE 3",
    b"RANGE 4",
    b"RANGE 5",
    b"RANGE 6",
    b"RATE S",
    b"RATE M",
    b"RATE F",
];

/// Whether `line` is a command line the real meter reader may send during
/// an instrument-only change: one of [`ALLOWED_METER_QUERIES`] or one of
/// [`ALLOWED_METER_SET_LINES`].
#[must_use]
pub fn is_allowed_instrument_only_line(line: &[u8]) -> bool {
    ALLOWED_METER_QUERIES
        .iter()
        .chain(ALLOWED_METER_SET_LINES.iter())
        .any(|a| *a == line)
}

/// How the fake bench is set up.
#[derive(Debug, Clone)]
pub struct Options {
    /// The host's default poll period in milliseconds (50 to 3600000).
    pub poll_ms: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self { poll_ms: 200 }
    }
}

/// The meter's side of its pseudo-terminal: the shared simulated meter.
struct MeterSide {
    meter: SimMeter,
}

impl DeviceSide for MeterSide {
    fn host_wrote(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.meter.write_all(bytes).is_err() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        while let Ok(n) = ListenLink::read(&mut self.meter, &mut buf, Duration::ZERO) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        out
    }

    fn tick(&mut self, _now: Instant, _interval: Duration) -> Vec<u8> {
        Vec::new()
    }

    fn take_unplug(&mut self) -> bool {
        self.meter.control().take_unplug_request()
    }

    fn power_on(&mut self) {
        self.meter.control().power_on();
    }
}

/// How often the radar sends a frame unless told otherwise.
const RADAR_DEFAULT_INTERVAL: Duration = Duration::from_millis(100);

/// The radar's side: a frame every interval, nothing read.
struct RadarSide {
    last: Option<Instant>,
}

impl DeviceSide for RadarSide {
    fn host_wrote(&mut self, _bytes: &[u8]) -> Vec<u8> {
        Vec::new()
    }

    fn tick(&mut self, now: Instant, interval: Duration) -> Vec<u8> {
        let every = if interval.is_zero() {
            RADAR_DEFAULT_INTERVAL
        } else {
            interval
        };
        if self.last.is_some_and(|t| now.duration_since(t) < every) {
            return Vec::new();
        }
        self.last = Some(now);
        SIM_RADAR_FRAME.to_vec()
    }
}

/// Bytes that are not a meter reply.
const METER_GARBAGE: &[u8] = b"\xff\xfe\x00\x80\xc3\x28junk";
/// A frame header with an impossible length, then junk, then a stray
/// footer.
const RADAR_GARBAGE: &[u8] = &[
    0xDE, 0xAD, 0xF4, 0xF3, 0xF2, 0xF1, 0xFF, 0xFF, 0x01, 0x02, 0x03, 0xBE, 0xEF, 0xF8, 0xF7, 0xF6,
    0xF5, 0x00, 0xFF,
];

/// A fake bench under one directory. Dropping it stops the device threads
/// and removes the serial links; the directory itself belongs to the
/// caller.
pub struct FakeBench {
    dir: PathBuf,
    meter: SerialFake,
    radar: SerialFake,
    meter_control: SimControl,
    hidden: Mutex<u64>,
}

impl std::fmt::Debug for FakeBench {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeBench")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl FakeBench {
    /// Builds the bench under `dir` (made if needed): the `sys` and `proc`
    /// trees, `dev/meter` and `dev/radar` on pseudo-terminals, an empty
    /// `state/` and `bench.toml`.
    ///
    /// `dir` must be an absolute path of printable ASCII without spaces
    /// or `..`, because the host's configuration refuses any other port or
    /// directory path.
    ///
    /// # Errors
    ///
    /// An I/O error, or `InvalidInput` for a path the host would refuse.
    pub fn create(dir: &Path, options: &Options) -> io::Result<Self> {
        let text = dir.to_string_lossy();
        if !text.starts_with('/')
            || !text.bytes().all(|b| b.is_ascii_graphic())
            || text.split('/').any(|c| c == "..")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the directory must be absolute, printable ASCII, no spaces, no '..'",
            ));
        }
        fs::create_dir_all(dir)?;
        build_tree(dir)?;
        fs::create_dir_all(dir.join("dev"))?;
        fs::create_dir_all(dir.join("state"))?;
        fs::create_dir_all(dir.join(".hidden"))?;
        let sim = SimMeter::new();
        let meter_control = sim.control();
        meter_control.set_primary_reply(b"5.0123E+00");
        let meter = SerialFake::start(&dir.join("dev/meter"), Box::new(MeterSide { meter: sim }))?;
        let radar = SerialFake::start(&dir.join("dev/radar"), Box::new(RadarSide { last: None }))?;
        let bench = Self {
            dir: dir.to_owned(),
            meter,
            radar,
            meter_control,
            hidden: Mutex::new(0),
        };
        fs::write(bench.config_path(), config_text(dir, options))?;
        Ok(bench)
    }

    /// The bench directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The configuration file for `saw-bench --config`.
    #[must_use]
    pub fn config_path(&self) -> PathBuf {
        self.dir.join("bench.toml")
    }

    /// The state directory for `saw-bench --state-dir`.
    #[must_use]
    pub fn state_dir(&self) -> PathBuf {
        self.dir.join("state")
    }

    /// The fake meter's control handle (the shared simulated meter state).
    #[must_use]
    pub fn meter_control(&self) -> &SimControl {
        &self.meter_control
    }

    /// Whether every command line the fake meter received is one of
    /// [`ALLOWED_METER_QUERIES`].
    #[must_use]
    pub fn meter_received_only_fixed_queries(&self) -> bool {
        self.meter_control.received_only(&ALLOWED_METER_QUERIES)
    }

    /// The meter's effect log: every state change the simulated meter
    /// actually applied, in order, with its cause (see
    /// [`sawbones_xdm1241::SimControl::effects`]). Ground truth for tests,
    /// reachable only from this side, never through the meter's link.
    #[must_use]
    pub fn meter_effects(&self) -> Vec<Effect> {
        self.meter_control.effects()
    }

    /// Whether the meter ever received a set line for a stimulus function
    /// (`CONF:CURR:*`, `CONF:RES`, `CONF:CONT`, `CONF:DIOD`, `CONF:CAP`).
    #[must_use]
    pub fn meter_received_stimulus_set(&self) -> bool {
        self.meter_control.received_stimulus_set()
    }

    /// Whether every command line the fake meter received is a fixed query
    /// or an instrument-only set line (see [`is_allowed_instrument_only_line`])
    /// and none was a stimulus set line.
    #[must_use]
    pub fn meter_received_only_instrument_only_lines(&self) -> bool {
        !self.meter_control.received_stimulus_set()
            && self
                .meter_control
                .received()
                .iter()
                .all(|l| is_allowed_instrument_only_line(l))
    }

    /// Diagnostics: (bytes of unasked garbage the meter's master accepted,
    /// garbage writes that failed or were short).
    #[must_use]
    pub fn meter_garbage_counts(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering;
        (
            self.meter.shared.garbage_written.load(Ordering::SeqCst),
            self.meter.shared.garbage_lost.load(Ordering::SeqCst),
        )
    }

    /// Whether the meter's (or the radar's) pseudo-terminal is plugged in.
    #[must_use]
    pub fn plugged(&self, device: Device) -> bool {
        use std::sync::atomic::Ordering;
        match device {
            Device::Meter => self.meter.shared.plugged.load(Ordering::SeqCst),
            Device::Radar => self.radar.shared.plugged.load(Ordering::SeqCst),
        }
    }

    fn side(&self, device: Device) -> &SerialFake {
        match device {
            Device::Meter => &self.meter,
            Device::Radar => &self.radar,
        }
    }

    /// Injects `fault`.
    ///
    /// # Errors
    ///
    /// An I/O error moving or writing a file for a `sysfs` fault.
    pub fn inject(&self, fault: &Fault) -> io::Result<()> {
        match fault {
            Fault::Unplug(d) => self.side(*d).knobs().cmds.push_back(Cmd::Unplug),
            Fault::Replug(d) => self.side(*d).knobs().cmds.push_back(Cmd::Replug),
            Fault::Silence(d) => self.side(*d).knobs().silent = true,
            Fault::Resume(d) => {
                let mut k = self.side(*d).knobs();
                k.silent = false;
                k.cut_next = false;
                k.delay = Duration::ZERO;
                k.interval = None;
            }
            Fault::CutNextReply(d) => self.side(*d).knobs().cut_next = true,
            Fault::GarbageInReply => {
                self.meter.knobs().reply_prefix = Some(METER_GARBAGE.to_vec());
            }
            Fault::GarbageAfterReply => {
                self.meter.knobs().reply_suffix = Some(METER_GARBAGE.to_vec());
            }
            Fault::Garbage(d) => {
                let bytes = match d {
                    Device::Meter => METER_GARBAGE,
                    Device::Radar => RADAR_GARBAGE,
                };
                self.side(*d).knobs().garbage.push_back(bytes.to_vec());
            }
            Fault::Slow(d, by) => {
                let mut k = self.side(*d).knobs();
                match d {
                    Device::Meter => k.delay = *by,
                    Device::Radar => k.interval = Some(*by),
                }
            }
            Fault::Identity(text) => self.meter_control.set_identity(text.as_bytes()),
            Fault::Reading(text) => self.meter_control.set_primary_reply(text.as_bytes()),
            Fault::SetApplyThenDrop => self.meter_control.fault_next_set(SetFault::ApplyThenDrop),
            Fault::SetDropBeforeApply => {
                self.meter_control.fault_next_set(SetFault::DropBeforeApply);
            }
            Fault::SetApplyNoAck => self.meter_control.fault_next_set(SetFault::ApplyNoAck),
            Fault::SetAckNoApply => self.meter_control.fault_next_set(SetFault::AckNoApply),
            Fault::SetNak => self.meter_control.fault_next_set(SetFault::Nak),
            Fault::SetThenPanel(f) => self.meter_control.fault_next_set(SetFault::ThenPanel(*f)),
            Fault::ReplugPowerOn => self.meter.knobs().cmds.push_back(Cmd::ReplugPowerOn),
            Fault::Dial(f) => self.meter_control.set_function(*f),
            Fault::DialAfter(n, f) => self.meter_control.turn_dial_after(*n, *f),
            Fault::SysfsVanish(rel) => self.hide(rel)?,
            Fault::SysfsRestore(rel) => self.restore(rel)?,
            Fault::SysfsEio(rel) => {
                // A Unix socket file: every open fails with ENXIO, for any
                // user including root, with no symlink and no `/proc` in
                // play (#390).
                self.replace(rel, |new| self.make_socket(new))?;
            }
            Fault::SysfsValue(rel, text) => {
                self.replace(rel, |new| fs::write(new, format!("{text}\n")))?;
            }
        }
        Ok(())
    }

    /// Leaves a socket file at `new` (inside `.hidden`): binds a listener
    /// there and drops it; the socket inode stays on disk. `sun_path` holds
    /// at most 107 bytes, so a long path is bound through the open `.hidden`
    /// directory (`/proc/self/fd/N/NAME`) instead; if that fails too, the
    /// error says so.
    fn make_socket(&self, new: &Path) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixListener;
        const LIMIT: usize = 107;
        if new.as_os_str().len() <= LIMIT {
            return UnixListener::bind(new).map(drop);
        }
        let name = new.file_name().ok_or_else(|| io::Error::other("no name"))?;
        let dir = fs::File::open(new.parent().ok_or_else(|| io::Error::other("no parent"))?)?;
        let short = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(name);
        if short.as_os_str().len() > LIMIT {
            return Err(io::Error::other("socket path too long for sun_path"));
        }
        UnixListener::bind(&short).map(drop)
    }

    fn hidden_slot(&self, rel: &str) -> PathBuf {
        self.dir.join(".hidden").join(rel.replace('/', "__"))
    }

    /// Moves the original of `rel` into `.hidden` (once), and removes
    /// whatever a fault put in its place.
    fn hide(&self, rel: &str) -> io::Result<()> {
        let path = self.dir.join(rel);
        let slot = self.hidden_slot(rel);
        let mut n = lock(&self.hidden);
        *n += 1;
        if slot.exists() {
            // Already hidden: a new fault replaces the old one.
            remove_any(&path)?;
            return Ok(());
        }
        fs::rename(&path, &slot)
    }

    /// Replaces the file at `rel` with whatever `make` builds, in one step
    /// (#371). The original is kept under `.hidden` (once). The new file is
    /// built beside it and renamed over the path, so a reader sees the old
    /// file or the new one and never a missing or half written one, as it
    /// would for a real attribute whose value changes in place.
    fn replace(&self, rel: &str, make: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
        let path = self.dir.join(rel);
        let slot = self.hidden_slot(rel);
        let mut n = lock(&self.hidden);
        *n += 1;
        if !slot.exists() {
            // A second name for the original file: the path keeps working
            // until the rename below.
            fs::hard_link(&path, &slot)?;
        }
        let new = self.dir.join(".hidden").join(".new");
        remove_any(&new)?;
        make(&new)?;
        fs::rename(&new, &path)
    }

    fn restore(&self, rel: &str) -> io::Result<()> {
        let path = self.dir.join(rel);
        let slot = self.hidden_slot(rel);
        if !slot.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no sysfs fault on that path",
            ));
        }
        // A rename replaces a file, socket or link at the path in one step. Only
        // a directory in the way (a vanished directory) has to go first.
        if fs::rename(&slot, &path).is_err() {
            remove_any(&path)?;
            fs::rename(&slot, &path)?;
        }
        Ok(())
    }
}

fn remove_any(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The `bench.toml` text for a bench under `dir`: the meter and radar on
/// their pseudo-terminal links, the sysfs sensors and the brain on the fake
/// trees, and two corroboration pairs that agree. The Pinecil is left out
/// (see the README).
#[must_use]
pub fn config_text(dir: &Path, options: &Options) -> String {
    let r = dir.display();
    let poll_ms = options.poll_ms;
    format!(
        r#"# The OS-level fake bench (sawbones-bench-fakes). Every path is under one directory.
[host]
poll_ms = {poll_ms}
history = 16
allow_stimulus = false
bench_max_volts = "12"
usb_sys_root = "{r}/sys"
heartbeat_s = 60

[[instrument]]
id = "meter"
kind = "xdm1241"
label = "fake-meter"
port = "{r}/dev/meter"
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
id = "accel"
kind = "accel"
sysfs = "{r}/sys/bus/iio/devices/iio:device1"

[[instrument]]
id = "lan"
kind = "netcheck"
interface = "eth0"
net_root = "{r}/sys/class/net"

[[instrument]]
id = "radar"
kind = "ld2410"
label = "fake-radar"
port = "{r}/dev/radar"
mark_set = "2026-12-01"

[[instrument]]
id = "brain"
kind = "brain"
sys_root = "{r}/sys"
proc_root = "{r}/proc"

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
"#
    )
}
