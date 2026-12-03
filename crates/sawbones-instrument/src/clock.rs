//! Time is passed in.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use sawbones_reading::UtcNanos;

/// Where a reader gets the time from. Readers never call the system clock
/// themselves, so a test is exact and the host can state its time source.
pub trait Clock: Send + Sync {
    /// The current time, UTC.
    fn now(&self) -> UtcNanos;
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
