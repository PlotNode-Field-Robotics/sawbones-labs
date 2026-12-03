//! The read-only KM003C reader.

use std::path::Path;
use std::sync::Arc;

use sawbones_instrument::sysfs::{self, SysfsDir};
use sawbones_instrument::vocab;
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
/// The unit basis is `InferredFromName`: the hwmon interface documents
/// millivolts, milliamps and millidegrees, the meter sends no unit, so this
/// reader applies it.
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
    endpoint: String,
    clock: Arc<dyn Clock>,
    health: HealthCounters,
    uncertainty_ns: u64,
    first_identity: Option<Identity>,
    /// Set by a link error: the next poll identifies again before it serves
    /// readings (conventions rule 6).
    needs_identify: bool,
    /// Latched by an identity change: every later call returns
    /// `IdentityChanged` until a fresh reader is built.
    identity_changed: bool,
    skipped_attributes: u64,
    /// Channels whose input file has been found by a poll. One that is not
    /// found later is missing, not never-there (#348).
    seen: Vec<Channel>,
}

impl std::fmt::Debug for Km003c {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Km003c")
            .field("id", &self.id)
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl Km003c {
    /// Builds a reader on one hwmon directory. Nothing is read yet.
    ///
    /// `id` becomes the first segment of every `source_id` and must pass
    /// [`vocab::check_instrument_id`] (at most 32 bytes, no `/`), else
    /// [`InstrumentError::InvalidId`]. `endpoint` is the operator's label for
    /// the meter. It is the provenance `broker` and `Identity.endpoint`; the
    /// reader never derives a label from the `device` link, because that path
    /// can carry the USB serial number. The hwmon directory itself (for
    /// example `/sys/class/hwmon/hwmon4`) is a fine label.
    pub fn new(
        id: Ident,
        endpoint: impl Into<String>,
        dir: SysfsDir,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        vocab::check_instrument_id(&id)?;
        Ok(Self {
            dir,
            id,
            endpoint: endpoint.into(),
            clock,
            health: HealthCounters::new(),
            uncertainty_ns: DEFAULT_UNCERTAINTY_NS,
            first_identity: None,
            needs_identify: false,
            identity_changed: false,
            skipped_attributes: 0,
            seen: Vec::new(),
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
    /// A label that cannot be read drops that one channel and is returned as
    /// the first failure; the other channels are still found.
    fn find_channels(
        &mut self,
        first_failure: &mut Option<InstrumentError>,
    ) -> Vec<(Channel, String)> {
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
                    match self.dir.read_trimmed(&label) {
                        Ok(text) => Channel::from_label(&text, kind),
                        Err(e) => {
                            first_failure.get_or_insert(e);
                            continue;
                        }
                    }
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
        found
    }

    fn observe(&self, channel: Channel, attr: &str) -> Result<Observation, InstrumentError> {
        let raw = self.dir.read_bytes(attr)?;
        let value = parse_milli(&raw)?;
        let decimal = DecimalValue::parse(&milli_to_decimal(value))
            .map_err(|_| InstrumentError::Unsupported("decimal text was not valid"))?;
        Ok(Observation {
            source_id: vocab::source_id(&self.id, channel.name())?,
            quantity: Ident::new(channel.quantity())
                .map_err(|_| InstrumentError::Unsupported("quantity name was not valid"))?,
            value: decimal,
            unit: channel.unit(),
            // The kernel interface documents the unit (hwmon sysfs ABI:
            // millivolts, milliamps, millidegrees) and the meter sends none,
            // so the unit is applied here, not declared by the device.
            unit_basis: UnitBasis::InferredFromName,
            received_at: self.clock.now(),
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: self.uncertainty_ns,
            },
            provenance: provenance(Transport::Sysfs, &self.endpoint, attr, &raw),
        })
    }

    fn check_name(&self) -> Result<String, InstrumentError> {
        self.dir.read_trimmed("name")
    }

    /// Notes a failure that means the link, not the data, went wrong.
    fn note_failure(&mut self, error: &InstrumentError) {
        match error {
            InstrumentError::IdentityChanged => self.identity_changed = true,
            InstrumentError::Io(_)
            | InstrumentError::Absent(_)
            | InstrumentError::Timeout { .. } => {
                self.needs_identify = true;
            }
            _ => {}
        }
    }

    /// One poll. Returns the observations and the first failure, if any;
    /// the caller records exactly one health event from the pair.
    fn poll_inner(
        &mut self,
    ) -> Result<(Vec<Observation>, Option<InstrumentError>), InstrumentError> {
        if self.identity_changed {
            return Err(InstrumentError::IdentityChanged);
        }
        // Reading `name` first makes a missing directory `Absent` and catches
        // a directory number that now belongs to some other device.
        if self.check_name()? != HWMON_NAME {
            return Err(InstrumentError::IdentityChanged);
        }
        // Identify on the first poll if the host has not, and again after a
        // link error, before serving readings.
        if self.first_identity.is_none() || self.needs_identify {
            self.identify_inner()?;
            self.needs_identify = false;
        }
        let mut first_failure = None;
        let channels = self.find_channels(&mut first_failure);
        // A channel found before whose input file is gone now is a missing
        // channel: the poll is partial (the first failure is `Absent`), so
        // health is `Degraded` and counts a link error, instead of the
        // channel being skipped as if it had never existed (#348). A channel
        // that comes back is read again and the poll is clean.
        if let Some(missing) = self
            .seen
            .iter()
            .find(|c| !channels.iter().any(|(found, _)| found == *c))
        {
            first_failure.get_or_insert(InstrumentError::Absent(format!(
                "channel {} input file is gone",
                missing.name()
            )));
        }
        for (c, _) in &channels {
            if !self.seen.contains(c) {
                self.seen.push(*c);
            }
        }
        let mut out = Vec::with_capacity(channels.len());
        for (channel, attr) in channels {
            match self.observe(channel, &attr) {
                Ok(o) => out.push(o),
                Err(e) => {
                    first_failure.get_or_insert(e);
                }
            }
        }
        Ok((out, first_failure))
    }

    fn identify_inner(&mut self) -> Result<Identity, InstrumentError> {
        let name = self.check_name()?;
        if name != HWMON_NAME {
            // Once a meter has been seen, a different name is a swap.
            if self.first_identity.is_some() {
                return Err(InstrumentError::IdentityChanged);
            }
            return Err(InstrumentError::Malformed(WorldText::new(
                &name,
                sawbones_instrument::RAW_TEXT_MAX_BYTES,
            )));
        }
        let identity = Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::UsbPowerMeter,
            endpoint: self.endpoint.clone(),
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
        let outcome = if self.identity_changed {
            Err(InstrumentError::IdentityChanged)
        } else {
            self.identify_inner()
        };
        if let Err(e) = &outcome {
            self.note_failure(e);
        } else {
            self.needs_identify = false;
        }
        self.health.record(self.clock.now(), outcome)
    }

    /// Every channel that could be read, in the order VBUS, IBUS, CC1, CC2,
    /// D+, D-, internal supply, temperature, with one health outcome: ok if
    /// all were read, partial (the first failure counted, health `Degraded`,
    /// never `Faulted` on its own) if some were, and an error if none were.
    /// A channel that an earlier poll read and whose input file is now gone
    /// counts as a failure (`Absent`, a link error), so the poll is partial
    /// and health says a channel is missing; a channel that was never there
    /// is simply left out.
    /// The poll fails as a whole only when nothing could be read or the
    /// identity check fails.
    /// After an identity change every poll returns `IdentityChanged`.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        let outcome = match self.poll_inner() {
            Ok((obs, None)) => {
                self.health.record_ok(self.clock.now());
                return Ok(obs);
            }
            Ok((obs, Some(failure))) if !obs.is_empty() => {
                self.note_failure(&failure);
                self.health.record_partial(self.clock.now(), &failure);
                return Ok(obs);
            }
            Ok((_, Some(failure))) => Err(failure),
            Err(e) => Err(e),
        };
        if let Err(e) = &outcome {
            self.note_failure(e);
        }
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
