//! The per-principal bucket budget for `render` (T.R.I.A.G.E. design, section
//! 7.3): how many bucketed values a principal may draw from one source in one
//! rolling hour.
//!
//! **A bucketed value** is one bucket of one series: a band or bars bucket
//! (a run of consecutive readings drawn as one bar), or a histogram bin. A
//! chart of `k` series with `b` buckets each is `k * b` values, charged to
//! the series' sources (two series of one source add up). The readings
//! behind a bucket are not counted, and `session_query` statistics are never
//! budgeted.
//!
//! The window slides: a charge made at time `t` counts until `t` plus one
//! hour, on the host's clock (the simulated clock in sim mode), and then
//! leaves. [`BucketBudget::try_charge`] charges a whole call or nothing. The
//! [`crate::tools::Bench`] keeps one [`BucketBudget`] per principal (one for
//! a connection with none), so every connection of a principal shares it.
//!
//! **A restart refills it.** The budget is in memory only: a daemon restart
//! gives every principal a full budget. Only the owner restarts the daemon,
//! and a budget is a pacing rule for readers of the bench, not a record.

use std::collections::{BTreeMap, VecDeque};

use sawbones_reading::UtcNanos;

/// The bucketed values one principal may draw from one source in a rolling
/// hour (design 7.3).
pub const BUCKET_BUDGET_PER_SOURCE_PER_HOUR: u64 = 512;

/// The length of the window, in nanoseconds: one hour.
pub const BUDGET_WINDOW_NS: i64 = 3_600_000_000_000;

/// A call that would go past a source's budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spent {
    /// Each source that is short: its id, the values the call needs and the
    /// values left now.
    pub short: Vec<(String, u64, u64)>,
    /// The earliest time at which enough charges have left the window for
    /// every short source to cover the call.
    pub refills_at: UtcNanos,
}

/// One principal's charges: per source, `(time, values)` oldest first.
#[derive(Debug, Default, Clone)]
pub struct BucketBudget {
    charges: BTreeMap<String, VecDeque<(i64, u64)>>,
}

fn live(at: i64, now: i64) -> bool {
    now.saturating_sub(at) < BUDGET_WINDOW_NS
}

impl BucketBudget {
    /// An unspent budget.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops what has left the window at `now`.
    fn expire(&mut self, now: i64) {
        for q in self.charges.values_mut() {
            while q.front().is_some_and(|(at, _)| !live(*at, now)) {
                q.pop_front();
            }
        }
        self.charges.retain(|_, q| !q.is_empty());
    }

    fn spent(&self, source: &str, now: i64) -> u64 {
        self.charges.get(source).map_or(0, |q| {
            q.iter()
                .filter(|(at, _)| live(*at, now))
                .fold(0u64, |a, (_, n)| a.saturating_add(*n))
        })
    }

    /// The values left for `source` at `now`.
    #[must_use]
    pub fn left(&self, source: &str, now: UtcNanos) -> u64 {
        BUCKET_BUDGET_PER_SOURCE_PER_HOUR.saturating_sub(self.spent(source, now.as_unix_nanos()))
    }

    /// The source with the fewest values left at `now`, with what is left:
    /// `None` while nothing is spent. Ties go to the lowest source id.
    #[must_use]
    pub fn lowest(&self, now: UtcNanos) -> Option<(String, u64)> {
        let t = now.as_unix_nanos();
        self.charges
            .keys()
            .map(|s| (s.clone(), self.left(s, now)))
            .filter(|(s, _)| self.spent(s, t) > 0)
            .min_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
    }

    /// Charges `wants` (source, values) at `now`, all or nothing. A refusal
    /// charges nothing.
    ///
    /// # Errors
    ///
    /// [`Spent`] when any source's values left are fewer than it wants.
    pub fn try_charge(&mut self, now: UtcNanos, wants: &[(String, u64)]) -> Result<(), Spent> {
        let t = now.as_unix_nanos();
        self.expire(t);
        let mut short = Vec::new();
        let mut refills = t;
        for (source, want) in wants {
            let left = self.left(source, now);
            if *want <= left {
                continue;
            }
            short.push((source.clone(), *want, left));
            // Walk the oldest charges out until enough is free.
            let mut free = left;
            let mut at = t;
            for (when, n) in self.charges.get(source).into_iter().flatten() {
                free = free.saturating_add(*n);
                at = when.saturating_add(BUDGET_WINDOW_NS);
                if free >= *want {
                    break;
                }
            }
            refills = refills.max(at);
        }
        if !short.is_empty() {
            return Err(Spent {
                short,
                refills_at: UtcNanos::from_unix_nanos(refills),
            });
        }
        for (source, want) in wants {
            self.charges
                .entry(source.clone())
                .or_default()
                .push_back((t, *want));
        }
        Ok(())
    }
}
