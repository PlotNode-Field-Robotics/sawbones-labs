//! [`Ld2410`]: the listen-only [`Instrument`].

use std::io;
use std::sync::Arc;
use std::time::Duration;

use sawbones_instrument::vocab::{self, quantity, unit};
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

/// Linux `ENODEV`: the device went away (a USB adapter unplugged mid-read).
const ENODEV: i32 = 19;

/// Default stated uncertainty on a timestamp: how old a frame can be when it
/// is read, nanoseconds. The module reports about ten times a second (to
/// verify); a poll drains everything waiting, so one second is a generous
/// stated bound, not a measurement. The host can override it with
/// [`PollConfig::uncertainty_ns`] through [`Ld2410::with_config`].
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
    /// [`InstrumentError::Timeout`]. Earlier silent polls are empty
    /// successes: they return no observations and record a success.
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
    clock: Arc<dyn Clock>,
    config: PollConfig,
    decoder: Decoder,
    counters: HealthCounters,
    silent_polls: u32,
    frames_seen: u64,
    frames_rejected: u64,
    latest: Option<Report>,
    /// What the decoder had discarded when the health counter last took it.
    discarded_reported: u64,
}

impl<L: ListenLink> Ld2410<L> {
    /// A reader with the default [`PollConfig`].
    ///
    /// `id` is our name for this module (for example `ld2410-0`). It becomes
    /// the first segment of every `source_id`, so it must pass
    /// [`vocab::check_instrument_id`]: at most 32 bytes and no `/`; otherwise
    /// this returns [`InstrumentError::InvalidId`]. `endpoint` is the label
    /// the host chooses, such as a resolved device name; it is not read from
    /// the device and becomes every observation's `broker`.
    pub fn new(
        id: Ident,
        endpoint: impl Into<String>,
        link: L,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        vocab::check_instrument_id(&id)?;
        Ok(Self {
            id,
            endpoint: endpoint.into(),
            link,
            clock,
            config: PollConfig::default(),
            decoder: Decoder::new(),
            counters: HealthCounters::new(),
            silent_polls: 0,
            frames_seen: 0,
            frames_rejected: 0,
            latest: None,
            discarded_reported: 0,
        })
    }

    /// Replaces the [`PollConfig`]. A zero `max_reads` or
    /// `silent_polls_before_timeout` is raised to one.
    #[must_use]
    pub fn with_config(mut self, mut config: PollConfig) -> Self {
        config.max_reads = config.max_reads.max(1);
        config.silent_polls_before_timeout = config.silent_polls_before_timeout.max(1);
        self.config = config;
        self
    }

    /// Well-formed frames decoded so far. This is the only evidence that
    /// anything is attached.
    pub fn frames_seen(&self) -> u64 {
        self.frames_seen
    }

    /// Frames that were framed but failed to parse (bad tail, energy out of
    /// range and so on), counted separately from health because a poll
    /// records one health event whatever else it saw.
    pub fn frames_rejected(&self) -> u64 {
        self.frames_rejected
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
        let metres =
            vocab::unit_of(unit::METRE).map_err(|_| InstrumentError::Unsupported("unit"))?;
        let mut out = Vec::with_capacity(8);
        let mut add = |channel: &str,
                       kind: &str,
                       value: String,
                       unit: Option<&Unit>|
         -> Result<(), InstrumentError> {
            let source_id = vocab::source_id(&self.id, channel)?;
            let quantity =
                Ident::new(kind).map_err(|_| InstrumentError::Unsupported("quantity"))?;
            let value = DecimalValue::parse(&value)
                .map_err(|_| InstrumentError::Unsupported("decimal value"))?;
            out.push(Observation {
                source_id,
                quantity,
                value,
                unit: unit.cloned(),
                // The protocol document gives distances in centimetres; the
                // module sends no unit. We applied it, so it is inferred.
                // Flags and energies have no unit.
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
        add("presence", quantity::FLAG, flag(state.is_present()), None)?;
        add("moving", quantity::FLAG, flag(state.has_moving()), None)?;
        add(
            "stationary",
            quantity::FLAG,
            flag(state.has_stationary()),
            None,
        )?;
        add(
            "moving_distance",
            quantity::DISTANCE,
            metres_text(report.moving_distance_cm),
            Some(&metres),
        )?;
        add(
            "stationary_distance",
            quantity::DISTANCE,
            metres_text(report.stationary_distance_cm),
            Some(&metres),
        )?;
        add(
            "detection_distance",
            quantity::DISTANCE,
            metres_text(report.detection_distance_cm),
            Some(&metres),
        )?;
        add(
            "moving_energy",
            quantity::LEVEL,
            report.moving_energy.to_string(),
            None,
        )?;
        add(
            "stationary_energy",
            quantity::LEVEL,
            report.stationary_energy.to_string(),
            None,
        )?;
        Ok(out)
    }
}

fn flag(b: bool) -> String {
    (if b { "1" } else { "0" }).to_owned()
}

/// Maps a link error to ours. A missing device node (or one that vanished
/// under us) is [`InstrumentError::Absent`]; anything else is
/// [`InstrumentError::Io`]. Only the error kind is kept: it is ours, not
/// the device's.
pub(crate) fn link_error(e: &io::Error) -> InstrumentError {
    if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(ENODEV) {
        InstrumentError::Absent(format!("{:?}", e.kind()))
    } else {
        InstrumentError::Io(format!("{:?}", e.kind()))
    }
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
    /// from this reader is the same, **a swapped module cannot be detected**,
    /// and this reader never reports `IdentityChanged`. It learns nothing
    /// about the module, so it records quiet: a module that has never sent a
    /// frame stays `Absent`.
    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        self.counters.record_quiet();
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

    /// One poll records exactly one health outcome:
    ///
    /// | What the poll saw | Outcome |
    /// | --- | --- |
    /// | At least one good frame (others may have been rejected) | ok |
    /// | A link error and no good frame | error |
    /// | Only rejected frames | error (`Malformed`) |
    /// | Silence, before any frame has ever been seen | quiet |
    /// | Silence after frames were seen, within the bound | quiet |
    /// | Silence after frames were seen, reaching the bound | error (`Timeout`) |
    ///
    /// Frames that failed to parse are counted in
    /// [`Ld2410::frames_rejected`], not as extra health events.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        let mut buf = [0u8; READ_CHUNK];
        let mut latest: Option<Report> = None;
        let mut first_bad: Option<FrameError> = None;
        let mut link_failure: Option<InstrumentError> = None;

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
                            Err(e) => {
                                self.frames_rejected = self.frames_rejected.saturating_add(1);
                                first_bad.get_or_insert(e);
                            }
                        }
                    }
                }
                Err(e) => {
                    link_failure = Some(link_error(&e));
                    break;
                }
            }
        }

        // Junk the decoder skipped is a count in health too (#358).
        let discarded = self.decoder.discarded_bytes();
        self.counters
            .record_discarded(discarded.saturating_sub(self.discarded_reported));
        self.discarded_reported = discarded;

        let now = self.clock.now();
        if let Some(report) = latest {
            self.silent_polls = 0;
            let result = self.observations(&report);
            self.latest = Some(report);
            return self.counters.record(now, result);
        }
        if let Some(e) = link_failure {
            return self.counters.record(now, Err(e));
        }
        if let Some(first) = first_bad {
            self.silent_polls = 0;
            let e = InstrumentError::Malformed(WorldText::new(first.code(), 64));
            return self.counters.record(now, Err(e));
        }
        if self.frames_seen == 0 {
            // Nothing has ever been heard: no evidence anything is attached,
            // and none that something is wrong.
            self.counters.record_quiet();
            return Ok(Vec::new());
        }
        self.silent_polls = self.silent_polls.saturating_add(1);
        if self.silent_polls >= self.config.silent_polls_before_timeout {
            let waited_ms = u64::from(self.silent_polls).saturating_mul(
                u64::try_from(self.config.read_timeout.as_millis()).unwrap_or(u64::MAX),
            );
            return self
                .counters
                .record(now, Err(InstrumentError::Timeout { waited_ms }));
        }
        self.counters.record_quiet();
        Ok(Vec::new())
    }

    fn health(&self) -> Health {
        self.counters.health()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_errors_map_to_absent_or_io() {
        assert_eq!(
            link_error(&io::Error::from(io::ErrorKind::NotFound)),
            InstrumentError::Absent("NotFound".to_owned())
        );
        assert_eq!(
            link_error(&io::Error::from_raw_os_error(ENODEV)),
            InstrumentError::Absent(format!("{:?}", io::Error::from_raw_os_error(ENODEV).kind()))
        );
        assert_eq!(
            link_error(&io::Error::from(io::ErrorKind::BrokenPipe)),
            InstrumentError::Io("BrokenPipe".to_owned())
        );
    }

    #[test]
    fn metres_text_is_exact() {
        assert_eq!(metres_text(0), "0.00");
        assert_eq!(metres_text(65535), "655.35");
    }
}
