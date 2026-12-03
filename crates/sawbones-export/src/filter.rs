//! "Send on change plus heartbeat" (alignment document, section 4d).
//!
//! A pure type: no clock, no I/O. The caller passes the time. For each
//! (`src`, `qty`) pair it says whether a sample should become an entry:
//! when the value text differs from the last emitted one, or when the
//! heartbeat interval has passed since the last emitted one.
//!
//! Every number here is a **proposal**, not a decision:
//!
//! | Parameter | Proposal | Why |
//! | --- | --- | --- |
//! | `heartbeat` | 60 s | A silent channel is still seen as alive once a minute; ten channels cost about 14 400 entries a day even when nothing changes |
//! | `max_tracked` | 4096 pairs | Bounds memory. A pair over the bound is always emitted and not remembered, so overflow can only add entries, never hide one |
//!
//! "Changed" means the value **text** differs, so `3.30` after `3.3` counts as
//! a change: the text is what the source sent. A clock that went backwards
//! past the last emission counts as a heartbeat, so a stepped clock cannot
//! silence a channel.

use std::collections::HashMap;
use std::time::Duration;

use sawbones_reading::UtcNanos;

/// Filter parameters. The defaults are proposals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilterConfig {
    /// Emit at least this often per pair. Zero emits every sample.
    pub heartbeat: Duration,
    /// Most pairs remembered at once.
    pub max_tracked: usize,
}

impl Default for FilterConfig {
    fn default() -> Self {
        Self {
            heartbeat: Duration::from_secs(60),
            max_tracked: 4096,
        }
    }
}

/// Why a sample is emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitReason {
    /// First sample of this pair.
    First,
    /// The value text changed.
    Changed,
    /// Unchanged, but the heartbeat interval has passed (or the clock stepped back).
    Heartbeat,
    /// The pair could not be remembered (table full), so it is emitted.
    Untracked,
}

/// The filter's answer for one sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Make an entry.
    Emit(EmitReason),
    /// Drop the sample.
    Skip,
}

struct Last {
    val: String,
    at: i64,
}

/// The filter state.
pub struct ChangeFilter {
    heartbeat_ns: i64,
    max_tracked: usize,
    last: HashMap<(String, String), Last>,
}

impl ChangeFilter {
    /// A filter with the given parameters.
    pub fn new(config: FilterConfig) -> Self {
        Self {
            heartbeat_ns: i64::try_from(config.heartbeat.as_nanos()).unwrap_or(i64::MAX),
            max_tracked: config.max_tracked,
            last: HashMap::new(),
        }
    }

    /// Number of pairs remembered.
    pub fn tracked(&self) -> usize {
        self.last.len()
    }

    /// Decides one sample. An emitted sample becomes the new baseline; a
    /// skipped one changes nothing.
    pub fn decide(&mut self, src: &str, qty: &str, val: &str, now: UtcNanos) -> Decision {
        let now = now.as_unix_nanos();
        let key = (src.to_owned(), qty.to_owned());
        if let Some(last) = self.last.get_mut(&key) {
            let reason = if last.val != val {
                Some(EmitReason::Changed)
            } else if now < last.at || now.saturating_sub(last.at) >= self.heartbeat_ns {
                Some(EmitReason::Heartbeat)
            } else {
                None
            };
            return match reason {
                Some(r) => {
                    last.val.clear();
                    last.val.push_str(val);
                    last.at = now;
                    Decision::Emit(r)
                }
                None => Decision::Skip,
            };
        }
        if self.last.len() >= self.max_tracked {
            return Decision::Emit(EmitReason::Untracked);
        }
        self.last.insert(
            key,
            Last {
                val: val.to_owned(),
                at: now,
            },
        );
        Decision::Emit(EmitReason::First)
    }

    /// Decides a host reading, using its receive time.
    pub fn decide_reading(&mut self, reading: &sawbones_reading::Reading) -> Decision {
        self.decide(
            reading.source_id().as_str(),
            reading.quantity().as_str(),
            reading.value().text(),
            reading.received_at(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: i64 = 1_000_000_000;

    fn t(s: i64) -> UtcNanos {
        UtcNanos::from_unix_nanos(s * SEC)
    }

    fn filter(heartbeat_s: u64, max: usize) -> ChangeFilter {
        ChangeFilter::new(FilterConfig {
            heartbeat: Duration::from_secs(heartbeat_s),
            max_tracked: max,
        })
    }

    #[test]
    fn the_first_sample_is_emitted_and_an_equal_one_is_not() {
        let mut f = filter(60, 8);
        assert_eq!(
            f.decide("a/x", "v", "1", t(0)),
            Decision::Emit(EmitReason::First)
        );
        assert_eq!(f.decide("a/x", "v", "1", t(1)), Decision::Skip);
        assert_eq!(f.decide("a/x", "v", "1", t(59)), Decision::Skip);
    }

    #[test]
    fn a_change_is_emitted_at_once_and_becomes_the_baseline() {
        let mut f = filter(60, 8);
        f.decide("a/x", "v", "1", t(0));
        assert_eq!(
            f.decide("a/x", "v", "2", t(1)),
            Decision::Emit(EmitReason::Changed)
        );
        assert_eq!(f.decide("a/x", "v", "2", t(2)), Decision::Skip);
        // Back to the old value is a change again.
        assert_eq!(
            f.decide("a/x", "v", "1", t(3)),
            Decision::Emit(EmitReason::Changed)
        );
    }

    #[test]
    fn the_heartbeat_fires_exactly_at_the_interval_and_restarts_from_it() {
        let mut f = filter(60, 8);
        f.decide("a/x", "v", "1", t(0));
        assert_eq!(f.decide("a/x", "v", "1", t(59)), Decision::Skip);
        assert_eq!(
            f.decide("a/x", "v", "1", t(60)),
            Decision::Emit(EmitReason::Heartbeat)
        );
        assert_eq!(f.decide("a/x", "v", "1", t(119)), Decision::Skip);
        assert_eq!(
            f.decide("a/x", "v", "1", t(120)),
            Decision::Emit(EmitReason::Heartbeat)
        );
    }

    #[test]
    fn a_skipped_sample_does_not_move_the_heartbeat() {
        let mut f = filter(10, 8);
        f.decide("a/x", "v", "1", t(0));
        f.decide("a/x", "v", "1", t(9));
        assert_eq!(
            f.decide("a/x", "v", "1", t(10)),
            Decision::Emit(EmitReason::Heartbeat)
        );
    }

    #[test]
    fn a_change_restarts_the_heartbeat() {
        let mut f = filter(60, 8);
        f.decide("a/x", "v", "1", t(0));
        f.decide("a/x", "v", "2", t(50));
        assert_eq!(f.decide("a/x", "v", "2", t(109)), Decision::Skip);
        assert_eq!(
            f.decide("a/x", "v", "2", t(110)),
            Decision::Emit(EmitReason::Heartbeat)
        );
    }

    #[test]
    fn pairs_are_independent() {
        let mut f = filter(60, 8);
        f.decide("a/x", "v", "1", t(0));
        assert_eq!(
            f.decide("a/x", "i", "1", t(1)),
            Decision::Emit(EmitReason::First)
        );
        assert_eq!(
            f.decide("b/x", "v", "1", t(1)),
            Decision::Emit(EmitReason::First)
        );
        assert_eq!(f.decide("a/x", "v", "1", t(2)), Decision::Skip);
        assert_eq!(f.tracked(), 3);
    }

    #[test]
    fn the_pair_key_cannot_be_confused_by_joining() {
        let mut f = filter(60, 8);
        f.decide("ab", "c", "1", t(0));
        assert_eq!(
            f.decide("a", "bc", "1", t(1)),
            Decision::Emit(EmitReason::First)
        );
    }

    #[test]
    fn value_text_is_compared_not_value() {
        let mut f = filter(60, 8);
        f.decide("a/x", "v", "3.3", t(0));
        assert_eq!(
            f.decide("a/x", "v", "3.30", t(1)),
            Decision::Emit(EmitReason::Changed)
        );
    }

    #[test]
    fn a_zero_heartbeat_emits_every_sample() {
        let mut f = filter(0, 8);
        f.decide("a/x", "v", "1", t(0));
        assert_eq!(
            f.decide("a/x", "v", "1", t(0)),
            Decision::Emit(EmitReason::Heartbeat)
        );
    }

    #[test]
    fn a_clock_that_steps_back_counts_as_a_heartbeat() {
        let mut f = filter(60, 8);
        f.decide("a/x", "v", "1", t(1000));
        assert_eq!(
            f.decide("a/x", "v", "1", t(5)),
            Decision::Emit(EmitReason::Heartbeat)
        );
        // The baseline moved back with it.
        assert_eq!(f.decide("a/x", "v", "1", t(6)), Decision::Skip);
    }

    #[test]
    fn extreme_times_do_not_overflow() {
        let mut f = ChangeFilter::new(FilterConfig {
            heartbeat: Duration::MAX,
            max_tracked: 2,
        });
        f.decide("a/x", "v", "1", UtcNanos::from_unix_nanos(i64::MIN));
        // The difference saturates at the largest value, which reaches the
        // (also saturated) heartbeat: emitted, and no overflow.
        assert_eq!(
            f.decide("a/x", "v", "1", UtcNanos::from_unix_nanos(i64::MAX)),
            Decision::Emit(EmitReason::Heartbeat)
        );
        assert_eq!(
            f.decide("a/x", "v", "1", UtcNanos::from_unix_nanos(i64::MAX)),
            Decision::Skip
        );
    }

    #[test]
    fn a_full_table_emits_and_forgets_rather_than_hide_a_sample() {
        let mut f = filter(60, 2);
        f.decide("a/1", "v", "1", t(0));
        f.decide("a/2", "v", "1", t(0));
        assert_eq!(
            f.decide("a/3", "v", "1", t(0)),
            Decision::Emit(EmitReason::Untracked)
        );
        assert_eq!(
            f.decide("a/3", "v", "1", t(1)),
            Decision::Emit(EmitReason::Untracked)
        );
        assert_eq!(f.tracked(), 2);
        // Tracked pairs still filter.
        assert_eq!(f.decide("a/1", "v", "1", t(1)), Decision::Skip);
    }

    #[test]
    fn zero_capacity_emits_everything() {
        let mut f = filter(60, 0);
        assert_eq!(
            f.decide("a/1", "v", "1", t(0)),
            Decision::Emit(EmitReason::Untracked)
        );
        assert_eq!(f.tracked(), 0);
    }
}
