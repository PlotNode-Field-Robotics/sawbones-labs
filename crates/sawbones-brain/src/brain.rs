//! [`BrainHealth`]: the bench computer as a read-only instrument.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use sawbones_instrument::sysfs::{find_by_name, SysfsDir};
use sawbones_instrument::vocab::{self, quantity, unit};
use sawbones_instrument::{
    provenance, Clock, Health, HealthCounters, Identity, Instrument, InstrumentError,
    InstrumentKind,
};
use sawbones_reading::{
    DecimalValue, Ident, Observation, TimestampQuality, Transport, UnitBasis, WorldText,
};
use serde::{Deserialize, Serialize};

use crate::attr::{thousandths_to_decimal, Attr};
use crate::kernel::BrainInfo;
use crate::throttle::{
    parse_throttled_word, ThrottleBit, ThrottleFlags, ThrottleReading, ThrottleSource,
};
use crate::{Note, Piece, Problem};

/// hwmon `name` values that are taken to be the fan controller, in order.
/// The mainline driver registers `emc2305` for the whole family (EMC2301,
/// 2302, 2303, 2305), from `drivers/hwmon/emc2305.c`
/// (<https://github.com/torvalds/linux/blob/master/drivers/hwmon/emc2305.c>).
/// The other three are a guess at what a downstream tree might register and
/// are **to verify**.
pub const FAN_HWMON_NAMES: [&str; 4] = ["emc2305", "emc2301", "emc2302", "emc2303"];

/// Directory (under the sysfs root) where older Raspberry Pi kernels put a
/// `get_throttled` file. See [`crate::throttle`]. Unverified on 6.12.
pub const THROTTLE_FIRMWARE_FILE_DIR: &str = "devices/platform/soc/soc:firmware";

/// The hwmon name of the Raspberry Pi firmware voltage monitor, from
/// `drivers/hwmon/raspberrypi-hwmon.c`.
const RPI_VOLT_NAME: &str = "rpi_volt";

/// Stated bound on the delay between a sysfs value changing and this host
/// reading it: one second. The hwmon and thermal files are read on demand,
/// but the fan and firmware drivers may cache for up to their own poll
/// interval (the firmware monitor polls every 2 seconds), so this is a
/// stated figure, not a measured one. To verify.
const HOST_RECEIVE_UNCERTAINTY_NS: u64 = 1_000_000_000;

/// Plausible range for a SoC temperature, in millidegrees Celsius. A value
/// outside it is a malformed reading, not a temperature.
const SOC_TEMPERATURE_RANGE_MILLI: (i64, i64) = (-100_000, 300_000);

/// Largest tachometer reading accepted, in RPM.
const FAN_RPM_MAX: i64 = 1_000_000;

/// Where the brain's files are. Production uses [`BrainRoots::system`];
/// tests point both at a temporary tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrainRoots {
    /// The `/sys` root.
    pub sys_root: PathBuf,
    /// The `/proc` root.
    pub proc_root: PathBuf,
}

impl BrainRoots {
    /// Roots at `sys_root` and `proc_root`.
    pub fn new(sys_root: impl Into<PathBuf>, proc_root: impl Into<PathBuf>) -> Self {
        Self {
            sys_root: sys_root.into(),
            proc_root: proc_root.into(),
        }
    }

    /// The real `/sys` and `/proc`.
    pub fn system() -> Self {
        Self::new("/sys", "/proc")
    }
}

/// The fan controller, as read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanStatus {
    /// Tachometer, revolutions per minute. The driver reports `0` when the
    /// tachometer count is outside its range, which includes a stopped fan.
    pub rpm: u32,
    /// `pwm1`, the **target** duty in the driver's raw 0 to 255 scale, if the
    /// attribute reads. It is the requested duty, not a measured one.
    pub pwm_duty: Option<u8>,
    /// `fan1_fault`, if the attribute exists and reads `0` or `1`.
    pub fault: Option<bool>,
}

/// The RTC, as read. A missing RTC is `present: false`, not an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtcInfo {
    /// Whether `class/rtc/rtc0` exists.
    pub present: bool,
    /// `class/rtc/rtc0/name`: the driver and device name, for example the
    /// PCF85063 driver and its I2C address (kernel `drivers/rtc/sysfs.c`
    /// writes `<driver> <device>`). Exact text is to verify.
    pub name: Option<WorldText>,
    /// Whether the name mentions `pcf85063`, decided on the raw text.
    pub looks_like_pcf85063: bool,
}

/// Everything one poll learned, typed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrainSnapshot {
    /// `thermal_zone0/temp`, in millidegrees Celsius.
    pub soc_temperature_millicelsius: i64,
    /// The fan controller, if a node was found and its tachometer read.
    pub fan: Option<FanStatus>,
    /// The throttle flags, if the kernel exposes any.
    pub throttle: Option<ThrottleReading>,
    /// The RTC.
    pub rtc: RtcInfo,
    /// Kernel and board.
    pub info: BrainInfo,
}

/// One value waiting to become an [`Observation`].
struct Sample {
    channel: &'static str,
    quantity: &'static str,
    value: String,
    unit: Option<&'static str>,
    dir: PathBuf,
    attr: String,
    raw: Vec<u8>,
}

impl Sample {
    fn new(
        channel: &'static str,
        quantity: &'static str,
        value: String,
        unit: Option<&'static str>,
        dir: &SysfsDir,
        attr: &str,
        raw: &[u8],
    ) -> Self {
        Self {
            channel,
            quantity,
            value,
            unit,
            dir: dir.path().to_path_buf(),
            attr: attr.to_owned(),
            raw: raw.to_vec(),
        }
    }

    fn flag(channel: &'static str, on: bool, dir: &SysfsDir, attr: &str, raw: &[u8]) -> Self {
        Self::new(
            channel,
            quantity::FLAG,
            u8::from(on).to_string(),
            None,
            dir,
            attr,
            raw,
        )
    }
}

/// The bench computer's own health, as a read-only instrument of kind
/// [`InstrumentKind::BrainHealth`].
///
/// A poll fails only if the SoC temperature cannot be read: every board has
/// it. Every other piece is optional. A piece that is absent is skipped. A
/// piece that is present but unreadable is skipped and listed in
/// [`BrainHealth::last_problems`], and the poll's single health outcome is
/// partial with the first such failure counted (convention rule 6): the
/// readings that were possible are still returned and health reads
/// `Degraded`, never `Faulted`, from partial polls.
///
/// The kernel release and the board model are this instrument's identity.
/// The first poll (or [`Instrument::identify`]) records them; a later poll
/// that reads a different value for either latches
/// [`InstrumentError::IdentityChanged`] until a fresh reader is built. A
/// file that cannot be read (for example hidden by `ProcSubset=pid`) is
/// listed in [`BrainHealth::last_notes`] and is not compared.
pub struct BrainHealth {
    id: Ident,
    endpoint: String,
    roots: BrainRoots,
    clock: Arc<dyn Clock>,
    counters: HealthCounters,
    first_seen: Option<FirstSeen>,
    latched: bool,
    problems: Vec<Problem>,
    notes: Vec<Note>,
}

/// The identity values first read. A value that could not be read the first
/// time is filled in the first time it can be, then compared from then on.
#[derive(Clone, Default)]
struct FirstSeen {
    kernel_release: Option<WorldText>,
    board_model: Option<WorldText>,
}

impl FirstSeen {
    /// Merges `info` in. `false` if a value read now differs from one seen
    /// before.
    fn accept(&mut self, info: &BrainInfo) -> bool {
        fn merge(seen: &mut Option<WorldText>, now: &Option<WorldText>) -> bool {
            match (seen.as_ref(), now) {
                (Some(a), Some(b)) => a == b,
                (None, Some(b)) => {
                    *seen = Some(b.clone());
                    true
                }
                _ => true,
            }
        }
        let kernel = merge(&mut self.kernel_release, &info.kernel_release);
        let board = merge(&mut self.board_model, &info.board_model);
        kernel && board
    }
}

impl BrainHealth {
    /// A reader named `id`. `endpoint` is the operator's label for this
    /// instrument (it is shown in [`Identity::endpoint`]); the files read are
    /// under `roots`. `id` is the first segment of every observation's
    /// `source_id`: at most 32 bytes, no `/` ([`InstrumentError::InvalidId`]
    /// otherwise).
    pub fn new(
        id: Ident,
        endpoint: impl Into<String>,
        roots: BrainRoots,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        vocab::check_instrument_id(&id)?;
        Ok(Self {
            id,
            endpoint: endpoint.into(),
            roots,
            clock,
            counters: HealthCounters::new(),
            first_seen: None,
            latched: false,
            problems: Vec::new(),
            notes: Vec::new(),
        })
    }

    /// Optional pieces that were present but unreadable in the last poll or
    /// snapshot.
    pub fn last_problems(&self) -> &[Problem] {
        &self.problems
    }

    /// Facts about the last poll that are not failures: identity files that
    /// are not there or not visible to this process.
    pub fn last_notes(&self) -> &[Note] {
        &self.notes
    }

    /// Takes one round of readings and returns them typed. Health is
    /// recorded exactly as for [`Instrument::poll`].
    pub fn snapshot(&mut self) -> Result<BrainSnapshot, InstrumentError> {
        self.sample().map(|(snapshot, _)| snapshot)
    }

    /// The USB inventory under this reader's sysfs root. Not part of
    /// [`Instrument::poll`]; see [`crate::usb`].
    pub fn usb_inventory(&self) -> Result<crate::usb::UsbInventory, InstrumentError> {
        crate::usb::read_inventory(&self.roots.sys_root)
    }

    /// Compares `info` with what was first seen. On a difference, latches
    /// and records the failure.
    fn check_identity(&mut self, info: &BrainInfo) -> Result<(), InstrumentError> {
        let seen = self.first_seen.get_or_insert_with(FirstSeen::default);
        if seen.accept(info) {
            return Ok(());
        }
        self.latched = true;
        self.counters
            .record_error(&InstrumentError::IdentityChanged);
        Err(InstrumentError::IdentityChanged)
    }

    /// Records the one health outcome of a call that went on to serve what
    /// it could: ok, or partial with the first problem counted. Partial
    /// calls hold health at `Degraded` and never make it `Faulted`.
    fn record_event(&mut self, now: sawbones_reading::UtcNanos) {
        match self.problems.first() {
            None => self.counters.record_ok(now),
            Some(p) => {
                let e = p.error.clone();
                self.counters.record_partial(now, &e);
            }
        }
    }

    fn sample(&mut self) -> Result<(BrainSnapshot, Vec<Observation>), InstrumentError> {
        let now = self.clock.now();
        if self.latched {
            let e = InstrumentError::IdentityChanged;
            self.counters.record_error(&e);
            return Err(e);
        }
        let mut problems = Vec::new();
        let mut notes = Vec::new();
        let result = self.sample_inner(&mut problems, &mut notes);
        self.problems = problems;
        self.notes = notes;
        let (snapshot, samples) = match result {
            Ok(v) => v,
            Err(e) => {
                self.counters.record_error(&e);
                return Err(e);
            }
        };
        self.check_identity(&snapshot.info)?;
        let observations = samples
            .into_iter()
            .map(|s| self.observation(s, now))
            .collect::<Result<Vec<_>, _>>();
        match observations {
            Ok(obs) => {
                self.record_event(now);
                Ok((snapshot, obs))
            }
            Err(e) => {
                self.counters.record_error(&e);
                Err(e)
            }
        }
    }

    fn observation(
        &self,
        s: Sample,
        now: sawbones_reading::UtcNanos,
    ) -> Result<Observation, InstrumentError> {
        let unit = match s.unit {
            Some(u) => Some(vocab::unit_of(u).map_err(internal_error)?),
            None => None,
        };
        let (unit_basis, unit) = match unit {
            // The unit comes from kernel ABI documentation, not from a
            // declaration the device sends, so it is inferred (rule 4).
            Some(u) => (UnitBasis::InferredFromName, Some(u)),
            None => (UnitBasis::Unknown, None),
        };
        Ok(Observation {
            source_id: vocab::source_id(&self.id, s.channel)?,
            quantity: Ident::new(s.quantity).map_err(internal_error)?,
            value: DecimalValue::parse(&s.value).map_err(internal_error)?,
            unit,
            unit_basis,
            received_at: now,
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: HOST_RECEIVE_UNCERTAINTY_NS,
            },
            provenance: provenance(
                Transport::Sysfs,
                &s.dir.display().to_string(),
                &s.attr,
                &s.raw,
            ),
        })
    }

    fn sample_inner(
        &self,
        problems: &mut Vec<Problem>,
        notes: &mut Vec<Note>,
    ) -> Result<(BrainSnapshot, Vec<Sample>), InstrumentError> {
        let sys = self.roots.sys_root.as_path();
        let mut samples = Vec::new();

        // The one required piece.
        let thermal = SysfsDir::new(sys.join("class").join("thermal").join("thermal_zone0"));
        let temp = Attr::read(&thermal, "temp")?;
        let milli = temp.int_in(SOC_TEMPERATURE_RANGE_MILLI.0, SOC_TEMPERATURE_RANGE_MILLI.1)?;
        samples.push(Sample::new(
            "soc",
            quantity::TEMP,
            thousandths_to_decimal(milli),
            Some(unit::CELSIUS),
            &thermal,
            "temp",
            &temp.raw,
        ));

        let fan = read_fan(sys, problems, &mut samples);
        let throttle = read_throttle(sys, problems, &mut samples);
        let rtc = read_rtc(sys, problems, &mut samples);
        let info = BrainInfo::read(&self.roots.proc_root, problems, notes);

        Ok((
            BrainSnapshot {
                soc_temperature_millicelsius: milli,
                fan,
                throttle,
                rtc,
                info,
            },
            samples,
        ))
    }
}

fn internal_error<E>(_: E) -> InstrumentError {
    InstrumentError::Unsupported("internal observation could not be built")
}

fn hwmon_class(sys: &Path) -> PathBuf {
    sys.join("class").join("hwmon")
}

fn read_fan(
    sys: &Path,
    problems: &mut Vec<Problem>,
    samples: &mut Vec<Sample>,
) -> Option<FanStatus> {
    let class = hwmon_class(sys);
    let node = FAN_HWMON_NAMES
        .iter()
        .find_map(|name| find_by_name(&class, name).into_iter().next());
    let Some(node) = node else {
        let class_dir = SysfsDir::new(&class);
        samples.push(Sample::flag(
            "fan_present",
            false,
            &class_dir,
            FAN_HWMON_NAMES[0],
            b"",
        ));
        return None;
    };
    let name_raw = node.read_bytes("name").unwrap_or_default();

    let tach = match Attr::read(&node, "fan1_input") {
        Ok(a) => a,
        // A node without a tachometer file: nothing to report.
        Err(InstrumentError::Absent(_)) => {
            samples.push(Sample::flag("fan_present", false, &node, "fan1_input", b""));
            return None;
        }
        Err(e) => {
            problems.push(Problem::new(Piece::Fan, e));
            return None;
        }
    };
    let rpm = match tach.int_in(0, FAN_RPM_MAX) {
        Ok(v) => u32::try_from(v).ok()?,
        Err(e) => {
            problems.push(Problem::new(Piece::Fan, e));
            return None;
        }
    };
    samples.push(Sample::flag("fan_present", true, &node, "name", &name_raw));
    samples.push(Sample::new(
        "fan",
        quantity::SPEED_ROTATIONAL,
        rpm.to_string(),
        Some(unit::RPM),
        &node,
        "fan1_input",
        &tach.raw,
    ));

    let pwm_duty = match Attr::read(&node, "pwm1") {
        Ok(a) => match a.int_in(0, 255) {
            Ok(v) => {
                let duty = u8::try_from(v).ok()?;
                // Raw 0 to 255 driver scale; no unit is claimed.
                samples.push(Sample::new(
                    "fan_pwm",
                    quantity::LEVEL,
                    duty.to_string(),
                    None,
                    &node,
                    "pwm1",
                    &a.raw,
                ));
                Some(duty)
            }
            Err(e) => {
                problems.push(Problem::new(Piece::Fan, e));
                None
            }
        },
        Err(InstrumentError::Absent(_)) => None,
        Err(e) => {
            problems.push(Problem::new(Piece::Fan, e));
            None
        }
    };

    let fault = match Attr::read(&node, "fan1_fault") {
        Ok(a) => match a.int_in(0, 1) {
            Ok(v) => {
                samples.push(Sample::flag(
                    "fan_fault",
                    v == 1,
                    &node,
                    "fan1_fault",
                    &a.raw,
                ));
                Some(v == 1)
            }
            Err(e) => {
                problems.push(Problem::new(Piece::Fan, e));
                None
            }
        },
        Err(InstrumentError::Absent(_)) => None,
        Err(e) => {
            problems.push(Problem::new(Piece::Fan, e));
            None
        }
    };

    Some(FanStatus {
        rpm,
        pwm_duty,
        fault,
    })
}

fn read_throttle(
    sys: &Path,
    problems: &mut Vec<Problem>,
    samples: &mut Vec<Sample>,
) -> Option<ThrottleReading> {
    // Preferred: the mainline hwmon node, which reports bit 16 only.
    if let Some(node) = find_by_name(&hwmon_class(sys), RPI_VOLT_NAME)
        .into_iter()
        .next()
    {
        match Attr::read(&node, "in0_lcrit_alarm") {
            Ok(a) => match a.int_in(0, 1) {
                Ok(v) => {
                    let bit = ThrottleBit::UnderVoltageHasOccurred;
                    let reading = ThrottleReading {
                        flags: ThrottleFlags::from_raw(if v == 1 { bit.mask() } else { 0 }),
                        known: bit.mask(),
                        source: ThrottleSource::HwmonRpiVolt,
                    };
                    push_throttle_samples(&reading, &node, "in0_lcrit_alarm", &a.raw, samples);
                    return Some(reading);
                }
                Err(e) => problems.push(Problem::new(Piece::Throttle, e)),
            },
            Err(InstrumentError::Absent(_)) => {}
            Err(e) => problems.push(Problem::new(Piece::Throttle, e)),
        }
    }

    // Fallback: a whole-word file, older kernels only.
    let fw = SysfsDir::new(sys.join(THROTTLE_FIRMWARE_FILE_DIR));
    match Attr::read(&fw, "get_throttled") {
        Ok(a) => match a.text().ok().and_then(parse_throttled_word) {
            Some(word) => {
                let reading = ThrottleReading {
                    flags: ThrottleFlags::from_raw(word),
                    known: crate::throttle::DOCUMENTED_MASK,
                    source: ThrottleSource::FirmwareFile,
                };
                push_throttle_samples(&reading, &fw, "get_throttled", &a.raw, samples);
                Some(reading)
            }
            None => {
                problems.push(Problem::new(Piece::Throttle, a.malformed()));
                None
            }
        },
        Err(InstrumentError::Absent(_)) => None,
        Err(e) => {
            problems.push(Problem::new(Piece::Throttle, e));
            None
        }
    }
}

fn push_throttle_samples(
    reading: &ThrottleReading,
    dir: &SysfsDir,
    attr: &str,
    raw: &[u8],
    samples: &mut Vec<Sample>,
) {
    for bit in ThrottleBit::ALL {
        if let Some(on) = reading.get(bit) {
            samples.push(Sample::flag(bit.channel(), on, dir, attr, raw));
        }
    }
}

fn read_rtc(sys: &Path, problems: &mut Vec<Problem>, samples: &mut Vec<Sample>) -> RtcInfo {
    let class = sys.join("class").join("rtc");
    let rtc = SysfsDir::new(class.join("rtc0"));
    if !rtc.path().is_dir() {
        samples.push(Sample::flag(
            "rtc_present",
            false,
            &SysfsDir::new(&class),
            "rtc0",
            b"",
        ));
        return RtcInfo {
            present: false,
            name: None,
            looks_like_pcf85063: false,
        };
    }
    let mut name = None;
    let mut looks = false;
    let mut raw = Vec::new();
    match Attr::read(&rtc, "name") {
        Ok(a) => {
            if let Ok(text) = a.text() {
                looks = text.to_ascii_lowercase().contains("pcf85063");
            }
            name = Some(WorldText::from_bytes_lossy(
                a.raw.trim_ascii_end(),
                sawbones_instrument::RAW_TEXT_MAX_BYTES,
            ));
            raw = a.raw;
        }
        Err(InstrumentError::Absent(_)) => {}
        Err(e) => problems.push(Problem::new(Piece::Rtc, e)),
    }
    samples.push(Sample::flag("rtc_present", true, &rtc, "name", &raw));
    RtcInfo {
        present: true,
        name,
        looks_like_pcf85063: looks,
    }
}

impl Instrument for BrainHealth {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::BrainHealth
    }

    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        let now = self.clock.now();
        if self.latched {
            let e = InstrumentError::IdentityChanged;
            self.counters.record_error(&e);
            return Err(e);
        }
        let mut problems = Vec::new();
        let mut notes = Vec::new();
        let info = BrainInfo::read(&self.roots.proc_root, &mut problems, &mut notes);
        self.problems = problems;
        self.notes = notes;
        self.check_identity(&info)?;
        self.record_event(now);
        // When neither file can be read, `claimed` is `None` and a swap of
        // the board cannot be detected; the notes say why.
        Ok(Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::BrainHealth,
            endpoint: self.endpoint.clone(),
            claimed: info.board_model.clone(),
            model: info.board_model,
            // The device-tree serial number identifies the owner's board and
            // is deliberately not read.
            serial: None,
            // The kernel release stands in for firmware: a different kernel
            // after a reboot is a different identity to the host.
            firmware: info.kernel_release,
        })
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        self.sample().map(|(_, observations)| observations)
    }

    fn health(&self) -> Health {
        self.counters.health()
    }
}
