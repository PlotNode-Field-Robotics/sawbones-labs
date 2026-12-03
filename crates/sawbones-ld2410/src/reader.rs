//! [`Ld2410`]: the listen-only [`Instrument`].

use std::time::Duration;

use sawbones_instrument::{
    provenance, Clock, Health, HealthCounters, Identity, Instrument, InstrumentError,
    InstrumentKind, ListenLink,
};
use sawbones_reading::{
    DecimalValue, Ident, Observation, TimestampQuality, Transport, Unit, UnitBasis, WorldText,
};

use crate::decoder::Decoder;
use crate::frame::{FrameError, Report};

/// Bytes read from the link in one call.
const READ_CHUNK: usize = 256;

/// The longest instrument id: the longest quantity name is
/// `stationary_distance`, and a source id may be 128 bytes in all.
const MAX_ID_BYTES: usize = Ident::MAX_BYTES - "/stationary_distance".len();

/// Stated bound on how old a frame can be when it is read, nanoseconds.
/// The module reports about ten times a second (to verify); a poll drains
/// everything waiting, so one second is a generous stated bound, not a
/// measurement.
pub const DEFAULT_UNCERTAINTY_NS: u64 = 1_000_000_000;

/// How [`Ld2410::poll`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollConfig {
    /// How long one read waits for bytes.
    pub read_timeout: Duration,
    /// Most reads in one poll. A poll also stops at the first read that
    /// returns nothing.
    pub max_reads: u32,
    /// Consecutive polls with no frame at all before a poll fails with
    /// [`InstrumentError::Timeout`]. Earlier silent polls return no
    /// observations.
    pub silent_polls_before_timeout: u32,
    /// The stated bound on measurement-to-receipt delay, nanoseconds.
    pub uncertainty_ns: u64,
}

impl Default for PollConfig {
    fn default() -> Self {
        Self {
            read_timeout: Duration::from_millis(100),
            max_reads: 16,
            silent_polls_before_timeout: 3,
            uncertainty_ns: DEFAULT_UNCERTAINTY_NS,
        }
    }
}

/// A listen-only LD2410C reader.
///
/// It owns a [`ListenLink`], which has no write method, so it cannot send the
/// module a command. See the crate docs for why that matters.
pub struct Ld2410<L: ListenLink> {
    id: Ident,
    endpoint: String,
    link: L,
    clock: Box<dyn Clock>,
    config: PollConfig,
    decoder: Decoder,
    counters: HealthCounters,
    silent_polls: u32,
    frames_seen: u64,
    latest: Option<Report>,
}

impl<L: ListenLink> Ld2410<L> {
    /// A reader with the default [`PollConfig`].
    ///
    /// `id` is our name for this module (for example `ld2410_bench`). It
    /// becomes the first segment of every `source_id`, so it must be a plain
    /// identifier with no `/` and short enough to leave room for the
    /// quantity name. `endpoint` is operator configuration, such as the
    /// serial port and its settings; it is not read from the device.
    pub fn new(
        id: Ident,
        endpoint: impl Into<String>,
        link: L,
        clock: Box<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        Self::with_config(id, endpoint, link, clock, PollConfig::default())
    }

    /// A reader with its own [`PollConfig`]. A zero `max_reads` or
    /// `silent_polls_before_timeout` is raised to one.
    pub fn with_config(
        id: Ident,
        endpoint: impl Into<String>,
        link: L,
        clock: Box<dyn Clock>,
        mut config: PollConfig,
    ) -> Result<Self, InstrumentError> {
        if id.as_str().contains('/') {
            return Err(InstrumentError::Unsupported(
                "instrument id must not contain a slash",
            ));
        }
        if id.as_str().len() > MAX_ID_BYTES {
            return Err(InstrumentError::Unsupported("instrument id is too long"));
        }
        config.max_reads = config.max_reads.max(1);
        config.silent_polls_before_timeout = config.silent_polls_before_timeout.max(1);
        Ok(Self {
            id,
            endpoint: endpoint.into(),
            link,
            clock,
            config,
            decoder: Decoder::new(),
            counters: HealthCounters::new(),
            silent_polls: 0,
            frames_seen: 0,
            latest: None,
        })
    }

    /// Well-formed frames decoded so far. This is the only evidence that
    /// anything is attached.
    pub fn frames_seen(&self) -> u64 {
        self.frames_seen
    }

    /// The newest good report from the last poll that had one.
    pub fn latest_report(&self) -> Option<&Report> {
        self.latest.as_ref()
    }

    /// The link, for inspection (a test can check that nothing was written).
    pub fn link(&self) -> &L {
        &self.link
    }

    /// The decoder, for its junk-byte count.
    pub fn decoder(&self) -> &Decoder {
        &self.decoder
    }

    fn observations(&self, report: &Report) -> Result<Vec<Observation>, InstrumentError> {
        let now = self.clock.now();
        let raw = report.raw_hex();
        let quality = TimestampQuality::HostReceive {
            uncertainty_ns: self.config.uncertainty_ns,
        };
        let metres = Unit::new("m").map_err(|_| InstrumentError::Unsupported("unit"))?;
        let mut out = Vec::with_capacity(7);
        let mut add =
            |name: &str, value: String, unit: Option<&Unit>| -> Result<(), InstrumentError> {
                let source_id = Ident::new(&format!("{}/{}", self.id, name))
                    .map_err(|_| InstrumentError::Unsupported("source id"))?;
                let quantity =
                    Ident::new(name).map_err(|_| InstrumentError::Unsupported("quantity"))?;
                let value = DecimalValue::parse(&value)
                    .map_err(|_| InstrumentError::Unsupported("decimal value"))?;
                out.push(Observation {
                    source_id,
                    quantity,
                    value,
                    unit: unit.cloned(),
                    // The protocol document gives distances in centimetres; the
                    // module sends no unit. An assumption, so inferred. Energies
                    // have no stated unit at all.
                    unit_basis: if unit.is_some() {
                        UnitBasis::InferredFromName
                    } else {
                        UnitBasis::Unknown
                    },
                    received_at: now,
                    source_timestamp: None,
                    timestamp_quality: quality,
                    provenance: provenance(Transport::Serial, &self.endpoint, "", raw.as_bytes()),
                });
                Ok(())
            };
        let state = report.target_state;
        add("presence", flag(state.is_present()), None)?;
        add("moving", flag(state.has_moving()), None)?;
        add("stationary", flag(state.has_stationary()), None)?;
        add(
            "moving_distance",
            metres_text(report.moving_distance_cm),
            Some(&metres),
        )?;
        add(
            "stationary_distance",
            metres_text(report.stationary_distance_cm),
            Some(&metres),
        )?;
        add("moving_energy", report.moving_energy.to_string(), None)?;
        add(
            "stationary_energy",
            report.stationary_energy.to_string(),
            None,
        )?;
        Ok(out)
    }
}

fn flag(b: bool) -> String {
    (if b { "1" } else { "0" }).to_owned()
}

/// Centimetres as exact metres with two decimals, by integer arithmetic.
pub(crate) fn metres_text(cm: u16) -> String {
    format!("{}.{:02}", cm / 100, cm % 100)
}

impl<L: ListenLink> Instrument for Ld2410<L> {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::SerialSensor
    }

    /// The module does not announce itself and a listen-only reader cannot
    /// ask, so the claimed identity, model, serial and firmware are all
    /// `None`. No link is touched. The only evidence of what is attached is
    /// [`Ld2410::frames_seen`]: well-formed frames. Because every identity
    /// from this reader is the same, a swapped module is not detected.
    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        Ok(Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::SerialSensor,
            endpoint: self.endpoint.clone(),
            claimed: None,
            model: None,
            serial: None,
            firmware: None,
        })
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        let mut buf = [0u8; READ_CHUNK];
        let mut latest: Option<Report> = None;
        let mut bad: Vec<FrameError> = Vec::new();
        let mut link_error: Option<InstrumentError> = None;

        for _ in 0..self.config.max_reads {
            match self.link.read(&mut buf, self.config.read_timeout) {
                Ok(0) => break,
                Ok(n) => {
                    let got = buf.get(..n).unwrap_or(&[]);
                    for item in self.decoder.push(got) {
                        match item {
                            Ok(report) => {
                                self.frames_seen = self.frames_seen.saturating_add(1);
                                latest = Some(report);
                            }
                            Err(e) => bad.push(e),
                        }
                    }
                }
                Err(e) => {
                    // Only the error kind is kept: it is ours, not the device's.
                    link_error = Some(InstrumentError::Io(format!("{:?}", e.kind())));
                    break;
                }
            }
        }

        // Bad frames and link errors are counted whether or not a good
        // frame also arrived. A later success resets the failure streak.
        for e in &bad {
            self.counters
                .record_error(&InstrumentError::Malformed(WorldText::new(e.code(), 64)));
        }
        if let Some(e) = &link_error {
            self.counters.record_error(e);
        }

        if let Some(report) = latest {
            self.silent_polls = 0;
            let now = self.clock.now();
            let result = self.observations(&report);
            self.latest = Some(report);
            return match result {
                Ok(obs) => {
                    self.counters.record_ok(now);
                    Ok(obs)
                }
                Err(e) => {
                    self.counters.record_error(&e);
                    Err(e)
                }
            };
        }
        if let Some(e) = link_error {
            return Err(e);
        }
        if let Some(first) = bad.first() {
            self.silent_polls = 0;
            return Err(InstrumentError::Malformed(WorldText::new(first.code(), 64)));
        }
        self.silent_polls = self.silent_polls.saturating_add(1);
        if self.silent_polls >= self.config.silent_polls_before_timeout {
            let waited_ms = u64::from(self.silent_polls).saturating_mul(
                u64::try_from(self.config.read_timeout.as_millis()).unwrap_or(u64::MAX),
            );
            let e = InstrumentError::Timeout { waited_ms };
            self.counters.record_error(&e);
            return Err(e);
        }
        Ok(Vec::new())
    }

    fn health(&self) -> Health {
        self.counters.health()
    }
}
