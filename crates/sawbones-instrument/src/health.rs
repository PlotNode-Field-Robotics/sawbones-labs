//! Instrument health, counted the same way by every reader.
//!
//! A reader records exactly one outcome per call:
//!
//! | Outcome | Call | When |
//! | --- | --- | --- |
//! | ok | [`HealthCounters::record_ok`] | Every channel was read. |
//! | partial | [`HealthCounters::record_partial`] | At least one channel was read and another failed. The first failure is recorded. |
//! | quiet | [`HealthCounters::record_quiet`] | The call learned nothing about the instrument: a listen-only device that has not spoken, `identify` on a device that cannot say who it is. |
//! | error | [`HealthCounters::record_error`] | Nothing was readable, or a result would mislead. |
//!
//! What each outcome does to the counters:
//!
//! | Outcome | Count | Present | `last_ok_at` | `consecutive_failures` |
//! | --- | --- | --- | --- | --- |
//! | ok | `ok` | yes | set | reset to 0 |
//! | partial | `partial`, and the error's own counter | yes | set | reset to 0 |
//! | quiet | `quiet` | unchanged | unchanged | unchanged |
//! | error | the error's own counter | `Absent` clears it, `Rejected` sets it, others leave it | unchanged | plus 1 |
//!
//! The state is derived from the counters, first match wins:
//!
//! | State | When |
//! | --- | --- |
//! | [`HealthState::Faulted`] | The identity changed (latched), or [`FAULTED_AFTER_FAILURES`] errors in a row. |
//! | [`HealthState::Absent`] | The instrument has never answered, or the last error said it is not there. |
//! | [`HealthState::Degraded`] | The last error is not yet followed by an ok or partial outcome, or the last counted outcome was partial. |
//! | [`HealthState::Ok`] | The last counted outcome was ok. |
//!
//! Bytes a reader drops unread are counted apart, in [`Health::discarded_bytes`]
//! ([`HealthCounters::record_discarded`]): that is not a call outcome and
//! changes no state or other counter.
//!
//! So partial polls hold the state at `Degraded` and never walk to `Faulted`
//! on their own, and quiet calls change no state: a device that has only
//! ever been quiet stays `Absent`.

use sawbones_reading::UtcNanos;
use serde::{Deserialize, Serialize};

use crate::InstrumentError;

/// Errors in a row (calls where nothing was readable) at which a reader is
/// [`HealthState::Faulted`]. Partial and quiet outcomes do not count.
pub const FAULTED_AFTER_FAILURES: u32 = 3;

/// The one-word summary of an instrument's health.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    /// The last counted call read every channel.
    Ok,
    /// The last counted call was partial, or recent errors, fewer than
    /// [`FAULTED_AFTER_FAILURES`] in a row.
    Degraded,
    /// [`FAULTED_AFTER_FAILURES`] or more errors in a row, or the identity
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
    /// When a call last read anything (an ok or partial outcome).
    pub last_ok_at: Option<UtcNanos>,
    /// Calls that read every channel.
    pub ok: u64,
    /// Calls that read some channels and failed on another. The failure is
    /// also counted in its own counter below.
    pub partial: u64,
    /// Calls that learned nothing about the instrument.
    pub quiet: u64,
    /// Calls that timed out.
    pub timeouts: u64,
    /// Calls the instrument refused.
    pub rejected: u64,
    /// Replies that could not be parsed.
    pub malformed: u64,
    /// Link errors and absences.
    pub link_errors: u64,
    /// Errors since the last ok or partial outcome.
    pub consecutive_failures: u32,
    /// Whether the identity stopped matching the one seen at start. Latched:
    /// only a fresh reader clears it.
    pub identity_changed: bool,
    /// Bytes a reader received and threw away unread: stale bytes dropped
    /// before a new command (line noise that arrived in the same read as a
    /// reply, a late reply), or junk skipped between frames. A count of
    /// bytes, never their content. It changes no state: noise that is
    /// dropped is not an error, but a link that keeps adding to this is
    /// noisy or failing (#358).
    #[serde(default)]
    pub discarded_bytes: u64,
}

/// The counters behind [`Health`]. A reader holds one and feeds it exactly
/// one outcome per call; the module docs give the rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthCounters {
    health: Health,
    present: bool,
    last_was_partial: bool,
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
                partial: 0,
                quiet: 0,
                timeouts: 0,
                rejected: 0,
                malformed: 0,
                link_errors: 0,
                consecutive_failures: 0,
                identity_changed: false,
                discarded_bytes: 0,
            },
            present: false,
            last_was_partial: false,
        }
    }

    /// Records a call at `now` that read every channel.
    pub fn record_ok(&mut self, now: UtcNanos) {
        self.health.ok = self.health.ok.saturating_add(1);
        self.health.last_ok_at = Some(now);
        self.health.consecutive_failures = 0;
        self.present = true;
        self.last_was_partial = false;
        self.refresh();
    }

    /// Records a call at `now` that read at least one channel and failed on
    /// another; `error` is the first failure. The error lands in its own
    /// counter as well as in `partial`. Data was read, so the instrument is
    /// present, `last_ok_at` is set and the run of errors ends. The state is
    /// `Degraded` (or `Faulted` if the identity changed): partial calls never
    /// reach `Faulted` on their own.
    pub fn record_partial(&mut self, now: UtcNanos, error: &InstrumentError) {
        self.health.partial = self.health.partial.saturating_add(1);
        self.count_error_kind(error);
        self.health.last_ok_at = Some(now);
        self.health.consecutive_failures = 0;
        self.present = true;
        self.last_was_partial = true;
        self.refresh();
    }

    /// Records a call that learned nothing about the instrument. Only the
    /// `quiet` count changes: a device that has only been quiet stays
    /// `Absent`, and quiet calls neither end nor extend a run of errors.
    pub fn record_quiet(&mut self) {
        self.health.quiet = self.health.quiet.saturating_add(1);
    }

    /// Adds `bytes` received and thrown away unread to
    /// [`Health::discarded_bytes`]. Nothing else changes: not a call outcome.
    pub fn record_discarded(&mut self, bytes: u64) {
        self.health.discarded_bytes = self.health.discarded_bytes.saturating_add(bytes);
    }

    /// Records a call where nothing was readable, or whose result would
    /// mislead.
    pub fn record_error(&mut self, error: &InstrumentError) {
        if !self.count_error_kind(error) {
            // A request the reader does not support, or a configuration
            // mistake, says nothing about the instrument's health.
            return;
        }
        match error {
            InstrumentError::Absent(_) => self.present = false,
            // A refusal is an answer: the instrument is there and talking.
            InstrumentError::Rejected(_) => self.present = true,
            _ => {}
        }
        self.health.consecutive_failures = self.health.consecutive_failures.saturating_add(1);
        self.last_was_partial = false;
        self.refresh();
    }

    /// Records the outcome of a call as ok or error and passes it through.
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

    /// Adds `error` to its own counter. `false` for an error that says
    /// nothing about the instrument.
    fn count_error_kind(&mut self, error: &InstrumentError) -> bool {
        let h = &mut self.health;
        match error {
            InstrumentError::Timeout { .. } => h.timeouts = h.timeouts.saturating_add(1),
            InstrumentError::Rejected(_) => h.rejected = h.rejected.saturating_add(1),
            InstrumentError::Malformed(_) => h.malformed = h.malformed.saturating_add(1),
            InstrumentError::IdentityChanged => h.identity_changed = true,
            InstrumentError::Absent(_) | InstrumentError::Io(_) => {
                h.link_errors = h.link_errors.saturating_add(1);
            }
            InstrumentError::Unsupported(_) | InstrumentError::InvalidId => return false,
        }
        true
    }

    fn refresh(&mut self) {
        let h = &mut self.health;
        h.state = if h.identity_changed || h.consecutive_failures >= FAULTED_AFTER_FAILURES {
            HealthState::Faulted
        } else if !self.present {
            HealthState::Absent
        } else if h.consecutive_failures > 0 || self.last_was_partial {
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

    fn timeout() -> InstrumentError {
        InstrumentError::Timeout { waited_ms: 500 }
    }

    #[test]
    fn quiet_then_quiet_stays_absent() {
        let mut c = HealthCounters::new();
        c.record_quiet();
        c.record_quiet();
        let h = c.health();
        assert_eq!(h.state, HealthState::Absent);
        assert_eq!((h.quiet, h.ok, h.partial), (2, 0, 0));
        assert_eq!(h.last_ok_at, None);
    }

    #[test]
    fn quiet_changes_no_state_and_does_not_reset_a_run_of_errors() {
        let mut c = HealthCounters::new();
        c.record_ok(T0);
        c.record_quiet();
        assert_eq!(c.health().state, HealthState::Ok);
        c.record_error(&timeout());
        c.record_error(&timeout());
        c.record_quiet();
        let h = c.health();
        assert_eq!(h.state, HealthState::Degraded);
        assert_eq!(h.consecutive_failures, 2);
        assert_eq!(h.last_ok_at, Some(T0));
        c.record_error(&timeout());
        assert_eq!(c.health().state, HealthState::Faulted);
        c.record_quiet();
        assert_eq!(c.health().state, HealthState::Faulted);
    }

    #[test]
    fn ok_then_three_partials_stays_degraded() {
        let mut c = HealthCounters::new();
        c.record_ok(T0);
        let t1 = UtcNanos::from_unix_nanos(2_000);
        for _ in 0..3 {
            c.record_partial(t1, &timeout());
        }
        let h = c.health();
        assert_eq!(h.state, HealthState::Degraded);
        assert_eq!((h.ok, h.partial, h.timeouts), (1, 3, 3));
        assert_eq!(h.consecutive_failures, 0);
        assert_eq!(h.last_ok_at, Some(t1));
    }

    #[test]
    fn ok_then_three_errors_is_faulted() {
        let mut c = HealthCounters::new();
        c.record_ok(T0);
        c.record_error(&timeout());
        c.record_error(&timeout());
        assert_eq!(c.health().state, HealthState::Degraded);
        c.record_error(&timeout());
        assert_eq!(c.health().state, HealthState::Faulted);
    }

    #[test]
    fn partial_then_ok_is_ok() {
        let mut c = HealthCounters::new();
        c.record_partial(T0, &InstrumentError::Io("EIO".to_owned()));
        assert_eq!(c.health().state, HealthState::Degraded);
        c.record_ok(T0);
        assert_eq!(c.health().state, HealthState::Ok);
    }

    #[test]
    fn a_first_partial_marks_a_never_heard_device_present() {
        let mut c = HealthCounters::new();
        c.record_partial(T0, &InstrumentError::Absent("in1_input".to_owned()));
        let h = c.health();
        assert_eq!(h.state, HealthState::Degraded);
        assert_eq!((h.partial, h.link_errors), (1, 1));
        assert_eq!(h.last_ok_at, Some(T0));
    }

    #[test]
    fn a_partial_ends_a_run_of_errors_and_errors_after_it_start_again() {
        let mut c = HealthCounters::new();
        c.record_ok(T0);
        c.record_error(&timeout());
        c.record_error(&timeout());
        c.record_partial(T0, &timeout());
        assert_eq!(c.health().consecutive_failures, 0);
        c.record_error(&timeout());
        c.record_error(&timeout());
        assert_eq!(c.health().state, HealthState::Degraded);
        c.record_error(&timeout());
        assert_eq!(c.health().state, HealthState::Faulted);
        // A partial poll after a fault means data is flowing again.
        c.record_partial(T0, &timeout());
        assert_eq!(c.health().state, HealthState::Degraded);
    }

    #[test]
    fn an_error_after_a_partial_is_degraded_and_counts_as_one_failure() {
        let mut c = HealthCounters::new();
        c.record_partial(T0, &timeout());
        c.record_error(&InstrumentError::Malformed(WorldText::new("??", 8)));
        let h = c.health();
        assert_eq!(h.state, HealthState::Degraded);
        assert_eq!(h.consecutive_failures, 1);
        assert_eq!((h.timeouts, h.malformed), (1, 1));
    }

    #[test]
    fn a_partial_with_an_unsupported_request_counts_only_as_partial() {
        let mut c = HealthCounters::new();
        c.record_partial(T0, &InstrumentError::Unsupported("range"));
        let h = c.health();
        assert_eq!(h.state, HealthState::Degraded);
        assert_eq!(
            (
                h.partial,
                h.timeouts,
                h.rejected,
                h.malformed,
                h.link_errors
            ),
            (1, 0, 0, 0, 0)
        );
    }

    #[test]
    fn an_identity_change_latches_through_every_outcome() {
        let mut c = HealthCounters::new();
        c.record_ok(T0);
        c.record_error(&InstrumentError::IdentityChanged);
        c.record_ok(T0);
        assert_eq!(c.health().state, HealthState::Faulted);
        c.record_partial(T0, &timeout());
        assert_eq!(c.health().state, HealthState::Faulted);
        c.record_quiet();
        assert_eq!(c.health().state, HealthState::Faulted);
        c.record_error(&timeout());
        assert_eq!(c.health().state, HealthState::Faulted);
        assert!(c.health().identity_changed);
    }

    #[test]
    fn an_identity_change_reported_in_a_partial_poll_latches() {
        let mut c = HealthCounters::new();
        c.record_partial(T0, &InstrumentError::IdentityChanged);
        assert_eq!(c.health().state, HealthState::Faulted);
        c.record_ok(T0);
        assert_eq!(c.health().state, HealthState::Faulted);
    }

    #[test]
    fn a_rejection_marks_a_never_heard_device_present() {
        let mut c = HealthCounters::new();
        c.record_error(&InstrumentError::Rejected(WorldText::new("nOK", 8)));
        assert_eq!(c.health().state, HealthState::Degraded);
    }

    #[test]
    fn health_serialises_its_new_counts() {
        let mut c = HealthCounters::new();
        c.record_quiet();
        c.record_partial(T0, &timeout());
        let json = serde_json::to_value(c.health()).unwrap();
        assert_eq!(json["quiet"], 1);
        assert_eq!(json["partial"], 1);
        assert_eq!(json["state"], "degraded");
    }
}
