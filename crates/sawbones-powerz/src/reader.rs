//! The read-only KM003C reader.

use std::path::Path;

use sawbones_instrument::sysfs::{self, SysfsDir};
use sawbones_instrument::{
    provenance, Clock, Health, HealthCounters, Identity, Instrument, InstrumentError,
    InstrumentKind,
};
use sawbones_reading::{
    DecimalValue, Ident, Observation, TimestampQuality, Transport, UnitBasis, WorldText,
};

use crate::channel::{AttrKind, Channel};
use crate::decimal::milli_to_decimal;

/// The hwmon `name` the upstream driver registers.
/// Source: `DRIVER_NAME` in
/// <https://raw.githubusercontent.com/torvalds/linux/master/drivers/hwmon/powerz.c>.
pub const HWMON_NAME: &str = "powerz";

/// Default stated bound on the delay between the meter measuring a value and
/// this host receiving it, in nanoseconds (100 ms).
///
/// The driver makes one USB round trip per attribute read, with a 5 ms wait
/// in the driver, so a full poll of eight channels takes tens of
/// milliseconds and the channels are **not** sampled at the same instant.
/// The figure is a stated bound chosen here, not something measured (to
/// verify on the bench). Change it with [`Km003c::with_uncertainty_ns`].
pub const DEFAULT_UNCERTAINTY_NS: u64 = 100_000_000;

/// Longest `instrument_id` accepted. Keeps `<id>/<channel>` inside the
/// 128 byte identifier limit.
const MAX_ID_BYTES: usize = 100;

/// How many `inN` indexes are probed. The driver has six (0 to 5).
const IN_PROBE: u32 = 16;
/// How many `currN` and `tempN` indexes are probed, from 1. The driver has one.
const CURR_TEMP_PROBE: u32 = 8;

/// Finds every directory under `class_dir` (normally `/sys/class/hwmon`)
/// whose `name` is `powerz`, sorted by path. A missing `class_dir` gives an
/// empty list. Two meters give two entries: the host chooses ids for them.
pub fn discover(class_dir: &Path) -> Vec<SysfsDir> {
    sysfs::find_by_name(class_dir, HWMON_NAME)
}

/// A POWER-Z KM003C (USB id 5FC9:0063, interface 0) read through the
/// `powerz` hwmon driver.
///
/// Read-only: the driver exposes read-only attributes and this reader has no
/// way to write one. It does not follow the module standard and is not
/// P1-ready.
///
/// **PROVISIONAL.** Written from the upstream kernel source. Not yet run
/// against a real meter.
pub struct Km003c {
    dir: SysfsDir,
    id: Ident,
    clock: Box<dyn Clock>,
    health: HealthCounters,
    uncertainty_ns: u64,
    first_identity: Option<Identity>,
    skipped_attributes: u64,
}

impl std::fmt::Debug for Km003c {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Km003c")
            .field("id", &self.id)
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl Km003c {
    /// Builds a reader on one hwmon directory. `id` becomes the first
    /// segment of every `source_id`, so it must not contain `/` and must be
    /// at most 100 bytes. Nothing is read yet.
    pub fn new(
        dir: SysfsDir,
        id: Ident,
        clock: impl Clock + 'static,
    ) -> Result<Self, InstrumentError> {
        if id.as_str().contains('/') {
            return Err(InstrumentError::Unsupported(
                "instrument id must not contain a slash",
            ));
        }
        if id.as_str().len() > MAX_ID_BYTES {
            return Err(InstrumentError::Unsupported(
                "instrument id is longer than 100 bytes",
            ));
        }
        Ok(Self {
            dir,
            id,
            clock: Box::new(clock),
            health: HealthCounters::new(),
            uncertainty_ns: DEFAULT_UNCERTAINTY_NS,
            first_identity: None,
            skipped_attributes: 0,
        })
    }

    /// Sets the stated timestamp bound in nanoseconds.
    #[must_use]
    pub fn with_uncertainty_ns(mut self, uncertainty_ns: u64) -> Self {
        self.uncertainty_ns = uncertainty_ns;
        self
    }

    /// How many channel attributes polls have skipped so far because their
    /// label was not one this reader knows, was in the wrong kind of
    /// attribute, or repeated a channel already read. A non-zero count means
    /// the driver differs from what this reader was written against.
    pub fn skipped_attributes(&self) -> u64 {
        self.skipped_attributes
    }

    /// The channels this poll would read, in output order, with the
    /// attribute file each is read from. Labels decide where they exist; an
    /// attribute with no label file falls back to the driver's own index.
    fn find_channels(&mut self) -> Result<Vec<(Channel, String)>, InstrumentError> {
        let mut found: Vec<(Channel, String)> = Vec::new();
        let probes = [
            (AttrKind::In, 0, IN_PROBE),
            (AttrKind::Curr, 1, CURR_TEMP_PROBE),
            (AttrKind::Temp, 1, CURR_TEMP_PROBE),
        ];
        for (kind, first, count) in probes {
            for index in first..first + count {
                let input = format!("{}{index}_input", kind.prefix());
                if !self.dir.has(&input) {
                    continue;
                }
                let label = format!("{}{index}_label", kind.prefix());
                let channel = if self.dir.has(&label) {
                    let text = self.dir.read_trimmed(&label)?;
                    Channel::from_label(&text, kind)
                } else {
                    Channel::default_for(kind, index)
                };
                match channel {
                    Some(c) if !found.iter().any(|(seen, _)| *seen == c) => found.push((c, input)),
                    _ => self.skipped_attributes = self.skipped_attributes.saturating_add(1),
                }
            }
        }
        found.sort_by_key(|(c, _)| *c);
        Ok(found)
    }

    fn source_id(&self, channel: Channel) -> Result<Ident, InstrumentError> {
        Ident::new(&format!("{}/{}", self.id, channel.name()))
            .map_err(|_| InstrumentError::Unsupported("instrument id makes an invalid source id"))
    }

    fn check_name(&self) -> Result<String, InstrumentError> {
        self.dir.read_trimmed("name")
    }

    fn poll_inner(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        // Reading `name` first makes a missing directory `Absent` and catches
        // a directory number that now belongs to some other device.
        if self.check_name()? != HWMON_NAME {
            return Err(InstrumentError::IdentityChanged);
        }
        let channels = self.find_channels()?;
        let mut out = Vec::with_capacity(channels.len());
        for (channel, attr) in channels {
            let raw = self.dir.read_bytes(&attr)?;
            let value = parse_milli(&raw)?;
            let decimal = DecimalValue::parse(&milli_to_decimal(value))
                .map_err(|_| InstrumentError::Unsupported("decimal text was not valid"))?;
            out.push(Observation {
                source_id: self.source_id(channel)?,
                quantity: Ident::new(channel.quantity())
                    .map_err(|_| InstrumentError::Unsupported("quantity name was not valid"))?,
                value: decimal,
                unit: channel.unit(),
                // The unit is the hwmon ABI convention, applied by this
                // project from the channel; the device declares none.
                unit_basis: UnitBasis::InferredFromName,
                received_at: self.clock.now(),
                source_timestamp: None,
                timestamp_quality: TimestampQuality::HostReceive {
                    uncertainty_ns: self.uncertainty_ns,
                },
                provenance: provenance(
                    Transport::Sysfs,
                    &self.dir.path().display().to_string(),
                    &attr,
                    &raw,
                ),
            });
        }
        Ok(out)
    }

    fn identify_inner(&mut self) -> Result<Identity, InstrumentError> {
        let name = self.check_name()?;
        if name != HWMON_NAME {
            return Err(InstrumentError::Malformed(WorldText::new(
                &name,
                sawbones_instrument::RAW_TEXT_MAX_BYTES,
            )));
        }
        let identity = Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::UsbPowerMeter,
            endpoint: self.dir.path().display().to_string(),
            claimed: Some(WorldText::new(
                &name,
                sawbones_instrument::RAW_TEXT_MAX_BYTES,
            )),
            // The hwmon node names the driver, not the model: the same
            // driver also binds the KM002C.
            model: None,
            serial: self.read_usb_serial(),
            firmware: None,
        };
        match &self.first_identity {
            Some(first) if !first.same_instrument(&identity) => {
                Err(InstrumentError::IdentityChanged)
            }
            Some(_) => Ok(identity),
            None => {
                self.first_identity = Some(identity.clone());
                Ok(identity)
            }
        }
    }

    /// The USB serial string, through the `device` link, if it can be read.
    ///
    /// To verify on hardware: the hwmon node is registered with the USB
    /// interface as its parent (`devm_hwmon_device_register_with_info(parent
    /// = &intf->dev, ...)` in powerz.c), so `device` should be the interface
    /// and `device/../serial` the USB device's `serial` attribute. Any
    /// failure to read it, and an empty value, give `None`.
    fn read_usb_serial(&self) -> Option<WorldText> {
        let usb_device = SysfsDir::new(self.dir.path().join("device").join(".."));
        let bytes = usb_device.read_bytes("serial").ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(WorldText::new(
            trimmed,
            sawbones_instrument::RAW_TEXT_MAX_BYTES,
        ))
    }
}

/// Parses an attribute's raw bytes as a signed integer count of thousandths.
fn parse_milli(raw: &[u8]) -> Result<i64, InstrumentError> {
    let malformed = || {
        InstrumentError::Malformed(WorldText::from_bytes_lossy(
            raw,
            sawbones_instrument::RAW_TEXT_MAX_BYTES,
        ))
    };
    let text = std::str::from_utf8(raw).map_err(|_| malformed())?;
    text.trim().parse::<i64>().map_err(|_| malformed())
}

impl Instrument for Km003c {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::UsbPowerMeter
    }

    /// The hwmon `name` must be `powerz`. The USB serial is read through the
    /// `device` link when reachable; otherwise `serial` is `None` (to
    /// verify on hardware).
    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        let outcome = self.identify_inner();
        self.health.record(self.clock.now(), outcome)
    }

    /// One observation per channel found, in the order VBUS, IBUS, CC1, CC2,
    /// D+, D-, internal supply, temperature. A read error on any attribute
    /// fails the whole poll and is counted.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        let outcome = self.poll_inner();
        self.health.record(self.clock.now(), outcome)
    }

    fn health(&self) -> Health {
        self.health.health()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_milli_accepts_signed_integers_with_whitespace() {
        assert_eq!(parse_milli(b"5012\n").unwrap(), 5012);
        assert_eq!(parse_milli(b" -250 \n").unwrap(), -250);
        assert_eq!(parse_milli(b"0").unwrap(), 0);
        assert_eq!(parse_milli(b"9223372036854775807").unwrap(), i64::MAX);
        assert_eq!(parse_milli(b"-9223372036854775808").unwrap(), i64::MIN);
    }

    #[test]
    fn parse_milli_rejects_everything_else() {
        for bad in [
            &b""[..],
            b"\n",
            b"5.012",
            b"5e3",
            b"0x10",
            b"five",
            b"9223372036854775808",
            b"12 34",
            b"\xff\xfe",
            b"5012\x00",
        ] {
            assert!(
                matches!(parse_milli(bad), Err(InstrumentError::Malformed(_))),
                "{bad:?}"
            );
        }
    }
}
