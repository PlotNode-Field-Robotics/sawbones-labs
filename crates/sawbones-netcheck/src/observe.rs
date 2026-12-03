//! Building [`Observation`]s. Observations carry no trust tier, and this
//! crate never builds a `Reading`.
//!
//! Every name goes through `vocab::source_id`. A name that cannot be made
//! into a channel is an error for a fixed name and a counted skip for a name
//! that came from a tool (see [`Built`]); nothing is dropped silently.

use sawbones_instrument::vocab;
use sawbones_instrument::{provenance, Clock, InstrumentError};
use sawbones_reading::{
    DecimalValue, Ident, Observation, Provenance, TimestampQuality, Transport, Unit, UnitBasis,
};

/// What a result needs to become observations: who the instrument is, what
/// time it is, and the label that goes in provenance.
pub(crate) struct Context<'a> {
    pub instrument: &'a Ident,
    pub clock: &'a dyn Clock,
    /// The operator's label for this instrument (provenance `broker`).
    pub endpoint: &'a str,
    /// Stated bound on the delay between measuring and receiving, in ns.
    pub uncertainty_ns: u64,
}

/// A unit and where it came from.
pub(crate) type UnitSpec = Option<(&'static str, UnitBasis)>;

/// Observations built, and how many per-item names could not be made into a
/// channel.
#[derive(Debug, Default)]
pub(crate) struct Built {
    pub observations: Vec<Observation>,
    /// Items skipped because their name is not a valid channel.
    pub skipped: usize,
}

impl Built {
    pub(crate) fn push(&mut self, o: Observation) {
        self.observations.push(o);
    }
}

impl Context<'_> {
    /// One observation. `InvalidId` if the instrument id or the channel
    /// breaks the `vocab` rules, or a quantity or unit is not an identifier.
    pub(crate) fn make(
        &self,
        channel: &str,
        quantity: &str,
        value: DecimalValue,
        unit: UnitSpec,
        provenance: Provenance,
    ) -> Result<Observation, InstrumentError> {
        let source_id = vocab::source_id(self.instrument, channel)?;
        let (unit, unit_basis) = match unit {
            Some((u, basis)) => (
                Some(Unit::new(u).map_err(|_| InstrumentError::InvalidId)?),
                basis,
            ),
            None => (None, UnitBasis::Unknown),
        };
        Ok(Observation {
            source_id,
            quantity: Ident::new(quantity).map_err(|_| InstrumentError::InvalidId)?,
            value,
            unit,
            unit_basis,
            received_at: self.clock.now(),
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: self.uncertainty_ns,
            },
            provenance,
        })
    }

    /// Provenance for a value taken from a tool's output: the instrument's
    /// label as `broker`, the fixed operation name as `topic`, and **no**
    /// payload. What the tool printed (neighbours' network names and hardware
    /// addresses, a test host's address) stays in the typed outcome only.
    pub(crate) fn command_provenance(&self, operation: &'static str) -> Provenance {
        provenance(Transport::Command, self.endpoint, operation, b"")
    }
}

/// A decimal for an unsigned integer. A `u64` always fits; the error is for
/// a `DecimalValue` that ever tightens its rules.
pub(crate) fn decimal_u64(n: u64) -> Result<DecimalValue, InstrumentError> {
    crate::decimal::from_u64(n).ok_or(InstrumentError::Unsupported(
        "a number could not be written as decimal text",
    ))
}
