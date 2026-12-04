//! The [`Pinecil`] reader: identify and poll over a [`GattSource`].

use std::sync::Arc;

use sawbones_instrument::vocab::{self, quantity, unit};
use sawbones_instrument::{
    Clock, Health, HealthCounters, Identity, Instrument, InstrumentError, InstrumentKind,
    RAW_TEXT_MAX_BYTES,
};
use sawbones_reading::{
    DecimalValue, Ident, Observation, Provenance, TimestampQuality, Transport, Unit, UnitBasis,
    UtcNanos, WorldText,
};

use crate::bulk::{parse_bulk, BulkData};
use crate::uuid::{CHAR_BUILD, CHAR_BULK_LIVE_DATA, CHAR_DEVICE_ID, CHAR_DEVICE_SERIAL};
use crate::GattSource;

/// Most bytes accepted for the build string. IronOS build strings are a
/// short version tag; anything longer is treated as malformed.
pub const BUILD_MAX_BYTES: usize = 64;

/// The model label this reader gives the iron. The device does not report a
/// model, so this is our label, constant, and makes `same_instrument` depend
/// on serial and firmware.
pub const MODEL_LABEL: &str = "Pinecil V2";

/// Stated bound, in nanoseconds, on the delay from the iron taking a value to
/// this host receiving it. A guess: one second, to tune on the real iron.
pub const DEFAULT_RECEIVE_UNCERTAINTY_NS: u64 = 1_000_000_000;

/// The channels a poll produces, in order: channel, quantity, unit (if any).
/// Quantity is the physical kind and the channel says which point (see
/// `docs/bench-mvp-conventions.md`, rule 2). The device sends no unit; the
/// scaling comes from the IronOS firmware source, so the basis is
/// `InferredFromName` for the channels with a unit.
pub const CHANNELS: [(&str, &str, Option<&str>); 8] = [
    ("tip", quantity::TEMP, Some(unit::CELSIUS)),
    ("setpoint", quantity::TEMP, Some(unit::CELSIUS)),
    ("handle", quantity::TEMP, Some(unit::CELSIUS)),
    ("input", quantity::VOLT_DC, Some(unit::VOLT)),
    // Estimated by the firmware from supply voltage and tip resistance.
    ("heater", quantity::POWER, Some(unit::WATT)),
    ("tip_resistance", quantity::RES, Some(unit::OHM)),
    ("power_level", quantity::LEVEL, None),
    ("mode", quantity::LEVEL, None),
];

/// Whether `label` contains a Bluetooth address in any common spelling:
/// twelve hexadecimal digits in a row once separators are removed.
fn looks_like_address(label: &str) -> bool {
    let digits: Vec<char> = label
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | '_' | '.'))
        .collect();
    digits
        .windows(12)
        .any(|w| w.iter().all(char::is_ascii_hexdigit))
}

/// A read-only Pinecil V2 telemetry reader.
pub struct Pinecil<G: GattSource> {
    id: Ident,
    endpoint: String,
    gatt: G,
    clock: Arc<dyn Clock>,
    counters: HealthCounters,
    first_identity: Option<Identity>,
    /// Set after a link error, and at the start: the next poll identifies
    /// the iron again before it serves readings.
    needs_identify: bool,
    source_ids: Vec<Ident>,
    quantities: Vec<Ident>,
    units: Vec<Option<Unit>>,
    uncertainty_ns: u64,
}

impl<G: GattSource> Pinecil<G> {
    /// A reader named `id`. `endpoint` is the operator's label for the
    /// iron (for example `pinecil-bench`); it appears in provenance
    /// `broker` and in [`Identity::endpoint`]. It must not be a Bluetooth
    /// address: the address lives only inside the [`GattSource`] backend.
    /// Fails with [`InstrumentError::InvalidId`] if `id` fails
    /// [`vocab::check_instrument_id`], or `endpoint` is not a valid
    /// identifier or contains a Bluetooth address.
    pub fn new(
        id: Ident,
        endpoint: impl Into<String>,
        gatt: G,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        vocab::check_instrument_id(&id)?;
        let endpoint = endpoint.into();
        Ident::new(&endpoint).map_err(|_| InstrumentError::InvalidId)?;
        if looks_like_address(&endpoint) {
            return Err(InstrumentError::InvalidId);
        }
        let mut source_ids = Vec::new();
        let mut quantities = Vec::new();
        let mut units = Vec::new();
        for (channel, quantity, unit) in CHANNELS {
            source_ids.push(vocab::source_id(&id, channel)?);
            quantities.push(Ident::new(quantity).map_err(|_| InstrumentError::InvalidId)?);
            units.push(unit.and_then(|u| vocab::unit_of(u).ok()));
        }
        Ok(Self {
            id,
            endpoint,
            gatt,
            clock,
            counters: HealthCounters::new(),
            first_identity: None,
            needs_identify: true,
            source_ids,
            quantities,
            units,
            uncertainty_ns: DEFAULT_RECEIVE_UNCERTAINTY_NS,
        })
    }

    /// Sets the stated receive-delay bound recorded with every observation.
    pub fn with_receive_uncertainty_ns(mut self, ns: u64) -> Self {
        self.uncertainty_ns = ns;
        self
    }

    /// The identity remembered from the first successful `identify`.
    pub fn first_identity(&self) -> Option<&Identity> {
        self.first_identity.as_ref()
    }

    /// One poll: identifies the iron first if it has not been identified
    /// (or after a link error), reads and decodes the bulk characteristic,
    /// records exactly one health event for the whole call, and returns the
    /// decoded words and the observations built from them.
    pub fn poll_bulk(&mut self) -> Result<(BulkData, Vec<Observation>), InstrumentError> {
        if self.counters.health().identity_changed {
            return Err(InstrumentError::IdentityChanged);
        }
        match self.poll_inner() {
            Ok((data, obs, now)) => {
                self.counters.record_ok(now);
                Ok((data, obs))
            }
            Err(e) => {
                if is_link_error(&e) {
                    self.needs_identify = true;
                }
                self.counters.record_error(&e);
                Err(e)
            }
        }
    }

    fn poll_inner(&mut self) -> Result<(BulkData, Vec<Observation>, UtcNanos), InstrumentError> {
        if self.needs_identify {
            self.identify_unrecorded()?;
        }
        let payload = self.gatt.read(CHAR_BULK_LIVE_DATA)?;
        let now = self.clock.now();
        let data = parse_bulk(&payload).map_err(|_| {
            InstrumentError::Malformed(WorldText::new(&hex(&payload), RAW_TEXT_MAX_BYTES))
        })?;
        let obs = self.observations(&data, &payload, now)?;
        Ok((data, obs, now))
    }

    /// Reads the identity, compares it with the first one and remembers it,
    /// without recording a health event (the caller records one).
    fn identify_unrecorded(&mut self) -> Result<Identity, InstrumentError> {
        let identity = self.read_identity()?;
        match &self.first_identity {
            None => self.first_identity = Some(identity.clone()),
            Some(first) if !first.same_instrument(&identity) => {
                return Err(InstrumentError::IdentityChanged);
            }
            Some(_) => {}
        }
        self.needs_identify = false;
        Ok(identity)
    }

    fn observations(
        &self,
        d: &BulkData,
        payload: &[u8],
        now: UtcNanos,
    ) -> Result<Vec<Observation>, InstrumentError> {
        let values = [
            d.tip_temp_c_text(),
            d.setpoint_c_text(),
            d.handle_temp_c_text(),
            d.input_volts_text(),
            d.est_watts_text(),
            d.tip_resistance_ohms_text(),
            d.power_level.to_string(),
            d.operating_mode_raw.to_string(),
        ];
        let provenance = Provenance {
            transport: Transport::Ble,
            broker: self.endpoint.clone(),
            topic: WorldText::new(&CHAR_BULK_LIVE_DATA.to_string(), RAW_TEXT_MAX_BYTES),
            raw_payload: WorldText::new(&hex(payload), RAW_TEXT_MAX_BYTES),
            retained: false,
        };
        let mut out = Vec::with_capacity(values.len());
        for (i, text) in values.iter().enumerate() {
            let malformed =
                || InstrumentError::Malformed(WorldText::new(&hex(payload), RAW_TEXT_MAX_BYTES));
            let value = DecimalValue::parse(text).map_err(|_| malformed())?;
            let unit = self.units.get(i).cloned().flatten();
            out.push(Observation {
                source_id: self.source_ids.get(i).cloned().ok_or_else(malformed)?,
                quantity: self.quantities.get(i).cloned().ok_or_else(malformed)?,
                value,
                unit_basis: if unit.is_some() {
                    UnitBasis::InferredFromName
                } else {
                    UnitBasis::Unknown
                },
                unit,
                received_at: now,
                source_timestamp: None,
                timestamp_quality: TimestampQuality::HostReceive {
                    uncertainty_ns: self.uncertainty_ns,
                },
                provenance: provenance.clone(),
            });
        }
        Ok(out)
    }

    fn read_identity(&mut self) -> Result<Identity, InstrumentError> {
        let build = self.gatt.read(CHAR_BUILD)?;
        if build.is_empty() || build.len() > BUILD_MAX_BYTES {
            return Err(InstrumentError::Malformed(WorldText::new(
                &hex(&build),
                RAW_TEXT_MAX_BYTES,
            )));
        }
        let serial = self.gatt.read(CHAR_DEVICE_SERIAL)?;
        let factory_id = self.gatt.read(CHAR_DEVICE_ID)?;
        let serial: [u8; 8] = serial.as_slice().try_into().map_err(|_| {
            InstrumentError::Malformed(WorldText::new(&hex(&serial), RAW_TEXT_MAX_BYTES))
        })?;
        let factory_id: [u8; 4] = factory_id.as_slice().try_into().map_err(|_| {
            InstrumentError::Malformed(WorldText::new(&hex(&factory_id), RAW_TEXT_MAX_BYTES))
        })?;
        let serial_text = format!(
            "{:016x}-{:08x}",
            u64::from_le_bytes(serial),
            u32::from_le_bytes(factory_id)
        );
        let build_text = WorldText::from_bytes_lossy(&build, RAW_TEXT_MAX_BYTES);
        Ok(Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::IronTelemetry,
            endpoint: self.endpoint.clone(),
            claimed: Some(build_text.clone()),
            model: Some(WorldText::new(MODEL_LABEL, 32)),
            serial: Some(WorldText::new(&serial_text, 32)),
            firmware: Some(build_text),
        })
    }
}

impl<G: GattSource> Instrument for Pinecil<G> {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::IronTelemetry
    }

    /// Reads the build string, device serial (8 bytes, little-endian; the
    /// MAC on a V2) and factory id (4 bytes, little-endian), in that order.
    /// The identity's `serial` is `<serial hex>-<factory id hex>`, `firmware`
    /// is the build string and `model` is the constant [`MODEL_LABEL`].
    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        let outcome = self.identify_unrecorded();
        match &outcome {
            Ok(_) => self.counters.record_ok(self.clock.now()),
            Err(e) => {
                if is_link_error(e) {
                    self.needs_identify = true;
                }
                self.counters.record_error(e);
            }
        }
        outcome
    }

    /// One bulk read, eight observations (identifying first if the iron has
    /// not been identified, or after a link error). After an identity
    /// change, returns [`InstrumentError::IdentityChanged`] without reading.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        self.poll_bulk().map(|(_, obs)| obs)
    }

    fn health(&self) -> Health {
        self.counters.health()
    }
}

/// Whether an error means the link to the iron failed, so the iron must be
/// identified again before readings are served.
fn is_link_error(e: &InstrumentError) -> bool {
    matches!(
        e,
        InstrumentError::Absent(_) | InstrumentError::Io(_) | InstrumentError::Timeout { .. }
    )
}

/// Lower-case hexadecimal of `bytes`, two digits per byte.
pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
