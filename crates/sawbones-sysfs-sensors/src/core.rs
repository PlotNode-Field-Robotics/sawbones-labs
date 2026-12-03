//! What every reader in this crate shares: identity bookkeeping, health,
//! attribute parsing and observation building.

use std::sync::Arc;

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::vocab;
use sawbones_instrument::{
    provenance, Clock, Health, HealthCounters, HealthState, Identity, InstrumentError,
    InstrumentKind, RAW_TEXT_MAX_BYTES,
};
use sawbones_reading::{
    DecimalValue, Ident, Observation, TimestampQuality, Transport, UnitBasis, UtcNanos, WorldText,
};

use crate::decimal::milli_to_decimal;

/// Default stated bound on how old a reading may be when it is received.
/// An operator choice, not something this project measured. See each
/// reader's documentation for why its default is what it is.
pub const DEFAULT_UNCERTAINTY_NS: u64 = 2_000_000_000;

pub(crate) struct Core {
    pub(crate) id: Ident,
    pub(crate) kind: InstrumentKind,
    /// The operator's label for where the sensor is. It is the only place
    /// text goes in `Identity::endpoint`, in provenance `broker` and in error
    /// text, so a path that names a device (a 1-Wire serial) never does.
    endpoint: String,
    pub(crate) dir: SysfsDir,
    clock: Arc<dyn Clock>,
    counters: HealthCounters,
    first_identity: Option<Identity>,
    pub(crate) uncertainty_ns: u64,
}

impl Core {
    pub(crate) fn new(
        id: Ident,
        endpoint: impl Into<String>,
        dir: SysfsDir,
        clock: Arc<dyn Clock>,
        uncertainty_ns: u64,
    ) -> Result<Self, InstrumentError> {
        vocab::check_instrument_id(&id)?;
        Ok(Self {
            id,
            kind: InstrumentKind::SysfsSensor,
            endpoint: endpoint.into(),
            dir,
            clock,
            counters: HealthCounters::new(),
            first_identity: None,
            uncertainty_ns,
        })
    }

    pub(crate) fn now(&self) -> UtcNanos {
        self.clock.now()
    }

    pub(crate) fn health(&self) -> Health {
        self.counters.health()
    }

    /// Reads one attribute. A failure names the operator's label and the
    /// attribute, never the directory path: the kernel's error text carries
    /// the whole path, and for a DS18B20 that path holds the probe's serial.
    pub(crate) fn read_attr(&self, attr: &str) -> Result<Vec<u8>, InstrumentError> {
        self.dir.read_bytes(attr).map_err(|e| match e {
            InstrumentError::Absent(_) => {
                InstrumentError::Absent(format!("{}/{attr}", self.endpoint))
            }
            InstrumentError::Io(_) => {
                InstrumentError::Io(format!("{}/{attr}: read failed", self.endpoint))
            }
            other => other,
        })
    }

    /// A latched identity change stops all readings until a fresh reader is
    /// built.
    pub(crate) fn refuse_if_identity_changed(&self) -> Result<(), InstrumentError> {
        if self.counters.health().identity_changed {
            Err(InstrumentError::IdentityChanged)
        } else {
            Ok(())
        }
    }

    pub(crate) fn identity(
        &self,
        claimed: Option<WorldText>,
        model: Option<WorldText>,
        serial: Option<WorldText>,
    ) -> Identity {
        Identity {
            instrument_id: self.id.clone(),
            kind: self.kind,
            endpoint: self.endpoint.clone(),
            claimed,
            model,
            serial,
            firmware: None,
        }
    }

    /// The identity of a sensor known by its driver `name` attribute.
    ///
    /// Before any identity is remembered, a name `accept` refuses is
    /// malformed. Once one is remembered, a readable name that differs from
    /// it (accepted or not) is a different instrument: an identity change.
    pub(crate) fn name_identity(
        &self,
        accept: impl Fn(&str) -> bool,
    ) -> Result<Identity, InstrumentError> {
        let raw = self.read_attr("name")?;
        let name = utf8(&raw)?.trim().to_owned();
        if name.is_empty() {
            return Err(malformed(&raw));
        }
        if let Some(first) = &self.first_identity {
            if first.claimed.as_ref() != Some(&world(&name)) {
                return Err(InstrumentError::IdentityChanged);
            }
        }
        if !accept(&name) {
            return Err(malformed(&raw));
        }
        Ok(self.identity(Some(world(&name)), Some(world(&name)), None))
    }

    /// Remembers the first identity and compares every later one with it.
    fn check_identity(&mut self, identity: Identity) -> Result<(), InstrumentError> {
        match &self.first_identity {
            Some(first) if !first.same_instrument(&identity) => {
                Err(InstrumentError::IdentityChanged)
            }
            Some(_) => Ok(()),
            None => {
                self.first_identity = Some(identity);
                Ok(())
            }
        }
    }

    /// Counts the outcome of an identify call and applies the
    /// same-instrument rule. A latched change is refused first.
    pub(crate) fn settle_identity(
        &mut self,
        now: UtcNanos,
        read: Result<Identity, InstrumentError>,
    ) -> Result<Identity, InstrumentError> {
        let outcome = self.refuse_if_identity_changed().and_then(|()| {
            let identity = read?;
            self.check_identity(identity.clone())?;
            Ok(identity)
        });
        match outcome {
            Ok(identity) => {
                self.counters.record_ok(now);
                Ok(identity)
            }
            Err(e) => {
                self.counters.record_error(&e);
                Err(e)
            }
        }
    }

    /// Starts a poll: refuses a latched identity change, then checks the
    /// identity just read against the first one (and remembers it if this is
    /// the first poll). A failure here is the poll's one health event and
    /// ends the poll. Success records nothing: [`Core::finish`] does.
    pub(crate) fn begin_poll(
        &mut self,
        read: Result<Identity, InstrumentError>,
    ) -> Result<UtcNanos, InstrumentError> {
        self.refuse_if_identity_changed()?;
        let now = self.now();
        match read.and_then(|identity| self.check_identity(identity)) {
            Ok(()) => Ok(now),
            Err(e) => {
                self.counters.record_error(&e);
                Err(e)
            }
        }
    }

    /// Turns the per-channel results of one poll into one health event.
    ///
    /// All channels read: a success. Some read: the first failure is counted
    /// and the readings are returned, unless that failure made the reader
    /// `Faulted`, when nothing is served (a faulted reader must not hand out
    /// readings, #323). None read: the first failure is counted and
    /// returned. One poll is always exactly one event, so a sensor that
    /// fails a whole transaction (a DHT22 giving up) counts once, not once
    /// per channel.
    pub(crate) fn finish(
        &mut self,
        now: UtcNanos,
        results: Vec<Result<Observation, InstrumentError>>,
    ) -> Result<Vec<Observation>, InstrumentError> {
        let mut observations = Vec::new();
        let mut first_error = None;
        for result in results {
            match result {
                Ok(o) => observations.push(o),
                Err(e) => {
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                }
            }
        }
        match first_error {
            None => {
                self.counters.record_ok(now);
                Ok(observations)
            }
            Some(e) => {
                self.counters.record_error(&e);
                if observations.is_empty() || self.counters.health().state == HealthState::Faulted {
                    Err(e)
                } else {
                    Ok(observations)
                }
            }
        }
    }

    /// Builds an observation. `value` is already exact decimal text.
    /// The triple is (channel, quantity, unit): the point measured (`probe`,
    /// `x`), the physical kind (`temp`, `accel`) and the unit spelling. Provenance records the operator's
    /// label, the attribute (`address`) and the bytes as received.
    ///
    /// The unit is always [`UnitBasis::InferredFromName`]: the kernel's
    /// documented attribute interface fixes it, the device did not send it.
    pub(crate) fn observation(
        &self,
        now: UtcNanos,
        (channel, quantity, unit): (&str, &str, &str),
        value: &str,
        address: &str,
        raw: &[u8],
    ) -> Result<Observation, InstrumentError> {
        let source_id = vocab::source_id(&self.id, channel)?;
        let quantity = Ident::new(quantity)
            .map_err(|_| InstrumentError::Unsupported("quantity is not a valid identifier"))?;
        let value = DecimalValue::parse(value)
            .map_err(|_| InstrumentError::Unsupported("value is not a plain decimal"))?;
        let unit = vocab::unit_of(unit)
            .map_err(|_| InstrumentError::Unsupported("unit is not a valid unit symbol"))?;
        Ok(Observation {
            source_id,
            quantity,
            value,
            unit: Some(unit),
            unit_basis: UnitBasis::InferredFromName,
            received_at: now,
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: self.uncertainty_ns,
            },
            provenance: provenance(Transport::Sysfs, &self.endpoint, address, raw),
        })
    }

    /// Reads one milli-unit attribute, checks it against `[lo, hi]` and
    /// builds the observation.
    pub(crate) fn milli_channel(
        &self,
        now: UtcNanos,
        attr: &str,
        (channel, quantity, unit): (&str, &str, &str),
        bounds: (i64, i64),
    ) -> Result<Observation, InstrumentError> {
        let raw = self.read_attr(attr)?;
        let milli = parse_milli(&raw, bounds)?;
        self.observation(
            now,
            (channel, quantity, unit),
            &milli_to_decimal(milli),
            attr,
            &raw,
        )
    }
}

/// The raw bytes as untrusted text, for an error.
pub(crate) fn malformed(raw: &[u8]) -> InstrumentError {
    InstrumentError::Malformed(WorldText::from_bytes_lossy(raw, RAW_TEXT_MAX_BYTES))
}

/// The bytes as UTF-8, or [`InstrumentError::Malformed`].
pub(crate) fn utf8(raw: &[u8]) -> Result<&str, InstrumentError> {
    std::str::from_utf8(raw).map_err(|_| malformed(raw))
}

/// Parses an integer the way the kernel prints one: an optional `-`, then
/// ASCII digits, then optional whitespace. No `+`, no spaces inside, no
/// empty text. Anything else is malformed.
pub(crate) fn parse_int(raw: &[u8]) -> Result<i64, InstrumentError> {
    let text = utf8(raw)?.trim();
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(malformed(raw));
    }
    text.parse().map_err(|_| malformed(raw))
}

/// [`parse_int`] with an inclusive range check.
pub(crate) fn parse_milli(raw: &[u8], (lo, hi): (i64, i64)) -> Result<i64, InstrumentError> {
    let value = parse_int(raw)?;
    if value < lo || value > hi {
        return Err(malformed(raw));
    }
    Ok(value)
}

/// Text from a device, kept as untrusted [`WorldText`].
pub(crate) fn world(text: &str) -> WorldText {
    WorldText::new(text, RAW_TEXT_MAX_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_int_accepts_only_what_the_kernel_prints() {
        assert_eq!(parse_int(b"23456\n").unwrap(), 23456);
        assert_eq!(parse_int(b"-5").unwrap(), -5);
        assert_eq!(parse_int(b"-0\n").unwrap(), 0);
        assert_eq!(parse_int(b"  7 \n").unwrap(), 7);
        for bad in [
            &b""[..],
            b"\n",
            b"-",
            b"+5",
            b"5 5",
            b"5.0",
            b"0x10",
            b"1e3",
            b"--5",
            b"99999999999999999999",
            b"\xff\xfe",
            b"12\x00",
            b"12\x1b[31m",
        ] {
            assert!(
                matches!(parse_int(bad), Err(InstrumentError::Malformed(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn parse_milli_range_is_inclusive_at_both_ends() {
        assert_eq!(parse_milli(b"-10", (-10, 10)).unwrap(), -10);
        assert_eq!(parse_milli(b"10", (-10, 10)).unwrap(), 10);
        assert!(parse_milli(b"-11", (-10, 10)).is_err());
        assert!(parse_milli(b"11", (-10, 10)).is_err());
    }
}
