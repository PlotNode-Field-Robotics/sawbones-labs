//! Time is passed in.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use sawbones_reading::UtcNanos;
use serde::{Deserialize, Serialize};

/// What a [`Clock`] is disciplined by. A stated fact about the host, set by
/// whoever builds the clock; this crate measures nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeSource {
    /// Not stated. The default, so a clock never claims more than it knows.
    #[default]
    Unknown,
    /// A battery-backed real-time clock, not corrected from outside.
    RealTimeClock,
    /// Network time (NTP or similar).
    NetworkTime,
    /// A satellite navigation receiver.
    Gnss,
}

/// Where a reader gets the time from. Readers never call the system clock
/// themselves, so a test is exact and the host can state its time source.
pub trait Clock: Send + Sync {
    /// The current time, UTC.
    fn now(&self) -> UtcNanos;

    /// What this clock is disciplined by. [`TimeSource::Unknown`] unless the
    /// host that built the clock says otherwise.
    fn source(&self) -> TimeSource {
        TimeSource::Unknown
    }
}

impl<T: Clock + ?Sized> Clock for Arc<T> {
    fn now(&self) -> UtcNanos {
        (**self).now()
    }

    fn source(&self) -> TimeSource {
        (**self).source()
    }
}

impl<T: Clock + ?Sized> Clock for Box<T> {
    fn now(&self) -> UtcNanos {
        (**self).now()
    }

    fn source(&self) -> TimeSource {
        (**self).source()
    }
}

/// The operating system's clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> UtcNanos {
        UtcNanos::now()
    }
}

/// A clock a test sets and steps by hand. Clones share the same time.
#[derive(Debug, Clone)]
pub struct ManualClock(Arc<AtomicI64>);

impl ManualClock {
    /// A clock that reads `start` until it is advanced.
    pub fn new(start: UtcNanos) -> Self {
        Self(Arc::new(AtomicI64::new(start.as_unix_nanos())))
    }

    /// Moves the clock forward by `nanos`.
    pub fn advance_nanos(&self, nanos: i64) {
        self.0.fetch_add(nanos, Ordering::SeqCst);
    }

    /// Sets the clock.
    pub fn set(&self, now: UtcNanos) {
        self.0.store(now.as_unix_nanos(), Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> UtcNanos {
        UtcNanos::from_unix_nanos(self.0.load(Ordering::SeqCst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_states_no_time_source_unless_told() {
        assert_eq!(SystemClock.source(), TimeSource::Unknown);
        assert_eq!(
            ManualClock::new(UtcNanos::from_unix_nanos(0)).source(),
            TimeSource::Unknown
        );
        assert_eq!(TimeSource::default(), TimeSource::Unknown);
    }

    #[test]
    fn shared_and_boxed_clocks_are_clocks() {
        let manual = ManualClock::new(UtcNanos::from_unix_nanos(42));
        let shared: Arc<dyn Clock> = Arc::new(manual.clone());
        let boxed: Box<dyn Clock> = Box::new(manual);
        fn read(c: impl Clock) -> i64 {
            c.now().as_unix_nanos()
        }
        assert_eq!(read(shared.clone()), 42);
        assert_eq!(read(boxed), 42);
        assert_eq!(shared.source(), TimeSource::Unknown);
    }

    #[test]
    fn a_manual_clock_only_moves_when_told() {
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(1_000));
        let shared = clock.clone();
        assert_eq!(clock.now().as_unix_nanos(), 1_000);
        shared.advance_nanos(500);
        assert_eq!(clock.now().as_unix_nanos(), 1_500);
        clock.set(UtcNanos::from_unix_nanos(7));
        assert_eq!(shared.now().as_unix_nanos(), 7);
    }
}
