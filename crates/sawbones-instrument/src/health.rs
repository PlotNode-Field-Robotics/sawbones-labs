//! Instrument health, counted the same way by every reader.

use sawbones_reading::UtcNanos;
use serde::{Deserialize, Serialize};

use crate::InstrumentError;

/// Consecutive failures at which a reader is [`HealthState::Faulted`].
pub const FAULTED_AFTER_FAILURES: u32 = 3;

/// The one-word summary of an instrument's health.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    /// The last call succeeded.
    Ok,
    /// Recent failures, fewer than [`FAULTED_AFTER_FAILURES`] in a row.
    Degraded,
    /// [`FAULTED_AFTER_FAILURES`] or more failures in a row, or the identity
    /// changed. Readings must not be served until the host re-identifies.
    Faulted,
    /// The instrument is not there, or has never answered.
    Absent,
}

/// A snapshot of an instrument's health.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    /// The summary.
    pub state: HealthState,
    /// When a call last succeeded.
    pub last_ok_at: Option<UtcNanos>,
    /// Successful calls.
    pub ok: u64,
    /// Calls that timed out.
    pub timeouts: u64,
    /// Calls the instrument refused.
    pub rejected: u64,
    /// Replies that could not be parsed.
    pub malformed: u64,
    /// Link errors and absences.
    pub link_errors: u64,
    /// Failures since the last success.
    pub consecutive_failures: u32,
    /// Whether the identity stopped matching the one seen at start. Latched:
    /// only a fresh reader clears it.
    pub identity_changed: bool,
}

/// The counters behind [`Health`]. A reader holds one and feeds it the
/// outcome of every call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthCounters {
    health: Health,
    present: bool,
}

impl Default for HealthCounters {
    fn default() -> Self {
        Self::new()
    }
}

impl HealthCounters {
    /// Counters for an instrument that has not answered yet.
    pub const fn new() -> Self {
        Self {
            health: Health {
                state: HealthState::Absent,
                last_ok_at: None,
                ok: 0,
                timeouts: 0,
                rejected: 0,
                malformed: 0,
                link_errors: 0,
                consecutive_failures: 0,
                identity_changed: false,
            },
            present: false,
        }
    }

    /// Records a successful call at `now`.
    pub fn record_ok(&mut self, now: UtcNanos) {
        self.health.ok = self.health.ok.saturating_add(1);
        self.health.last_ok_at = Some(now);
        self.health.consecutive_failures = 0;
        self.present = true;
        self.refresh();
    }

    /// Records a failed call.
    pub fn record_error(&mut self, error: &InstrumentError) {
        let h = &mut self.health;
        match error {
            InstrumentError::Timeout { .. } => h.timeouts = h.timeouts.saturating_add(1),
            InstrumentError::Rejected(_) => h.rejected = h.rejected.saturating_add(1),
            InstrumentError::Malformed(_) => h.malformed = h.malformed.saturating_add(1),
            InstrumentError::IdentityChanged => h.identity_changed = true,
            InstrumentError::Absent(_) => {
                h.link_errors = h.link_errors.saturating_add(1);
                self.present = false;
            }
            InstrumentError::Io(_) => h.link_errors = h.link_errors.saturating_add(1),
            // A request the reader does not support says nothing about the
            // instrument's health.
            InstrumentError::Unsupported(_) | InstrumentError::InvalidId => return,
        }
        // A refusal is an answer: the instrument is there and talking.
        if matches!(error, InstrumentError::Rejected(_)) {
            self.present = true;
        }
        self.health.consecutive_failures = self.health.consecutive_failures.saturating_add(1);
        self.refresh();
    }

    /// Records the outcome of a call and passes it through.
    pub fn record<T>(
        &mut self,
        now: UtcNanos,
        outcome: Result<T, InstrumentError>,
    ) -> Result<T, InstrumentError> {
        match &outcome {
            Ok(_) => self.record_ok(now),
            Err(e) => self.record_error(e),
        }
        outcome
    }

    /// The current snapshot.
    pub const fn health(&self) -> Health {
        self.health
    }

    fn refresh(&mut self) {
        let h = &mut self.health;
        h.state = if h.identity_changed || h.consecutive_failures >= FAULTED_AFTER_FAILURES {
            HealthState::Faulted
        } else if !self.present {
            HealthState::Absent
        } else if h.consecutive_failures > 0 {
            HealthState::Degraded
        } else {
            HealthState::Ok
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_reading::WorldText;

    const T0: UtcNanos = UtcNanos::from_unix_nanos(1_000);

    #[test]
    fn starts_absent_and_becomes_ok_on_the_first_answer() {
        let mut c = HealthCounters::new();
        assert_eq!(c.health().state, HealthState::Absent);
        c.record_ok(T0);
        assert_eq!(c.health().state, HealthState::Ok);
        assert_eq!(c.health().last_ok_at, Some(T0));
    }

    #[test]
    fn timeouts_degrade_then_fault_and_one_success_recovers() {
        let mut c = HealthCounters::new();
        c.record_ok(T0);
        c.record_error(&InstrumentError::Timeout { waited_ms: 500 });
        assert_eq!(c.health().state, HealthState::Degraded);
        c.record_error(&InstrumentError::Timeout { waited_ms: 500 });
        c.record_error(&InstrumentError::Timeout { waited_ms: 500 });
        assert_eq!(c.health().state, HealthState::Faulted);
        assert_eq!(c.health().timeouts, 3);
        c.record_ok(T0);
        assert_eq!(c.health().state, HealthState::Ok);
        assert_eq!(c.health().consecutive_failures, 0);
    }

    #[test]
    fn each_error_lands_in_its_own_counter() {
        let mut c = HealthCounters::new();
        c.record_error(&InstrumentError::Rejected(WorldText::new("nOK", 8)));
        c.record_error(&InstrumentError::Malformed(WorldText::new("??", 8)));
        c.record_error(&InstrumentError::Io("EIO".to_owned()));
        let h = c.health();
        assert_eq!(
            (h.rejected, h.malformed, h.link_errors, h.timeouts),
            (1, 1, 1, 0)
        );
    }

    #[test]
    fn an_identity_change_latches_faulted_through_later_successes() {
        let mut c = HealthCounters::new();
        c.record_ok(T0);
        c.record_error(&InstrumentError::IdentityChanged);
        c.record_ok(T0);
        assert_eq!(c.health().state, HealthState::Faulted);
        assert!(c.health().identity_changed);
    }

    #[test]
    fn an_unsupported_request_does_not_count_against_the_instrument() {
        let mut c = HealthCounters::new();
        c.record_ok(T0);
        c.record_error(&InstrumentError::Unsupported("range"));
        assert_eq!(c.health().state, HealthState::Ok);
        assert_eq!(c.health().consecutive_failures, 0);
    }

    #[test]
    fn going_absent_after_answering_reads_absent_not_degraded() {
        let mut c = HealthCounters::new();
        c.record_ok(T0);
        c.record_error(&InstrumentError::Absent("no /dev/ttyUSB0".to_owned()));
        assert_eq!(c.health().state, HealthState::Absent);
    }

    #[test]
    fn record_passes_the_outcome_through() {
        let mut c = HealthCounters::new();
        assert_eq!(c.record(T0, Ok(7)), Ok(7));
        let err: Result<u8, _> = c.record(T0, Err(InstrumentError::Timeout { waited_ms: 1 }));
        assert!(err.is_err());
        assert_eq!((c.health().ok, c.health().timeouts), (1, 1));
    }
}
