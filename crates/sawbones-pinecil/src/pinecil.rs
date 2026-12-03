//! The [`Pinecil`] reader: identify and poll over a [`GattSource`].

use std::sync::Arc;

use sawbones_instrument::{
    Clock, Health, HealthCounters, Identity, Instrument, InstrumentError, InstrumentKind,
    RAW_TEXT_MAX_BYTES,
};
use sawbones_reading::{
    DecimalValue, Ident, IdentError, Observation, Provenance, TimestampQuality, Transport, Unit,
    UnitBasis, UtcNanos, WorldText,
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

/// The channels a poll produces, in order: channel, unit (if any).
const CHANNELS: [(&str, Option<&str>); 8] = [
    ("tip_temp", Some("°C")),
    ("setpoint", Some("°C")),
    ("handle_temp", Some("°C")),
    ("input_volt", Some("V")),
    ("power", Some("W")),
    ("tip_resistance", Some("Ω")),
    ("power_level", None),
    ("mode", None),
];

/// A read-only Pinecil V2 telemetry reader.
pub struct Pinecil<G: GattSource> {
    id: Ident,
    endpoint: String,
    gatt: G,
    clock: Arc<dyn Clock>,
    counters: HealthCounters,
    first_identity: Option<Identity>,
    source_ids: Vec<Ident>,
    quantities: Vec<Ident>,
    units: Vec<Option<Unit>>,
    uncertainty_ns: u64,
}

impl<G: GattSource> Pinecil<G> {
    /// A reader named `id` for the device at `device_address` (a Bluetooth
    /// address, supplied by the operator; it is used as the endpoint in
    /// provenance and identity and never read from the iron). Fails if `id`
    /// is too long to form `<id>/<channel>` source ids.
    pub fn new(
        id: Ident,
        device_address: &str,
        gatt: G,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, IdentError> {
        let mut source_ids = Vec::new();
        let mut quantities = Vec::new();
        let mut units = Vec::new();
        for (channel, unit) in CHANNELS {
            source_ids.push(Ident::new(&format!("{id}/{channel}"))?);
            quantities.push(Ident::new(channel)?);
            units.push(unit.and_then(|u| Unit::new(u).ok()));
        }
        Ok(Self {
            id,
            endpoint: device_address.to_owned(),
            gatt,
            clock,
            counters: HealthCounters::new(),
            first_identity: None,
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

    /// Reads and decodes the bulk characteristic once, records the outcome
    /// in the health counters, and returns the decoded words and the
    /// observations built from them.
    pub fn poll_bulk(&mut self) -> Result<(BulkData, Vec<Observation>), InstrumentError> {
        if self.counters.health().identity_changed {
            return Err(InstrumentError::IdentityChanged);
        }
        let payload = match self.gatt.read(CHAR_BULK_LIVE_DATA) {
            Ok(p) => p,
            Err(e) => {
                self.counters.record_error(&e);
                return Err(e);
            }
        };
        let now = self.clock.now();
        let data = match parse_bulk(&payload) {
            Ok(d) => d,
            Err(_) => {
                let e =
                    InstrumentError::Malformed(WorldText::new(&hex(&payload), RAW_TEXT_MAX_BYTES));
                self.counters.record_error(&e);
                return Err(e);
            }
        };
        match self.observations(&data, &payload, now) {
            Ok(obs) => {
                self.counters.record_ok(now);
                Ok((data, obs))
            }
            Err(e) => {
                self.counters.record_error(&e);
                Err(e)
            }
        }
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
        let identity = match self.read_identity() {
            Ok(i) => i,
            Err(e) => {
                self.counters.record_error(&e);
                return Err(e);
            }
        };
        match &self.first_identity {
            None => self.first_identity = Some(identity.clone()),
            Some(first) if !first.same_instrument(&identity) => {
                let e = InstrumentError::IdentityChanged;
                self.counters.record_error(&e);
                return Err(e);
            }
            Some(_) => {}
        }
        self.counters.record_ok(self.clock.now());
        Ok(identity)
    }

    /// One bulk read, eight observations. After an identity change, returns
    /// [`InstrumentError::IdentityChanged`] without reading.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        self.poll_bulk().map(|(_, obs)| obs)
    }

    fn health(&self) -> Health {
        self.counters.health()
    }
}

/// Lower-case hexadecimal of `bytes`, two digits per byte.
pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
