//! Building [`Observation`]s. Observations carry no trust tier, and this
//! crate never builds a `Reading`.

use sawbones_instrument::{provenance, Clock};
use sawbones_reading::{
    DecimalValue, Ident, Observation, Provenance, TimestampQuality, Unit, UnitBasis,
};

use crate::runner::CommandLine;

/// What a result needs to become observations: who the instrument is and
/// what time it is.
pub(crate) struct Context<'a> {
    pub instrument: &'a Ident,
    pub clock: &'a dyn Clock,
    /// Stated bound on the delay between measuring and receiving, in ns.
    pub uncertainty_ns: u64,
}

impl Context<'_> {
    /// One observation. `None` only if a fixed channel or quantity name is
    /// not a valid identifier, which the tests rule out.
    pub(crate) fn make(
        &self,
        channel: &str,
        quantity: &str,
        value: DecimalValue,
        unit: Option<&str>,
        provenance: Provenance,
    ) -> Option<Observation> {
        let source_id = Ident::new(&format!("{}/{channel}", self.instrument)).ok()?;
        let unit = match unit {
            Some(u) => Some(Unit::new(u).ok()?),
            None => None,
        };
        let unit_basis = if unit.is_some() {
            UnitBasis::InferredFromName
        } else {
            UnitBasis::Unknown
        };
        Some(Observation {
            source_id,
            quantity: Ident::new(quantity).ok()?,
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
}

/// Provenance for a value taken from a tool's output: the tool name as
/// endpoint, the arguments as address, the head of the raw output as payload.
pub(crate) fn command_provenance(command: &CommandLine, raw: &[u8]) -> Provenance {
    provenance(
        sawbones_reading::Transport::Command,
        command.program().name(),
        &command.display_args(),
        raw,
    )
}
